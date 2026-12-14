#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use klipdeck_audio::backend::{
    AudioBackend, AudioBackendConfig, BackendError, CallbackWatchdog, SilentZeroDetector,
    WatchdogStatus, DEFAULT_WATCHDOG_STALL_MS, SILENT_ZERO_FRAMES_THRESHOLD,
};
use klipdeck_audio::clipper::LiveClipper;
use klipdeck_audio::linux_pipewire::{
    evaluate_watchdog_transition, is_pipewire_available, BoundaryResampler, DummySilentClock,
    PipeWireBackend,
};
use klipdeck_audio::mixer::{hash_id, AudioMixer, MixerCommand, TriggerVoicePayload};
use klipdeck_audio::{INTERNAL_CHANNELS, INTERNAL_SAMPLE_RATE_HZ};
use klipdeck_core::protocol::{BusId, PadBus, PlayMode};
use ringbuf::traits::Producer;

// ============================================================================
// Thread-scoped zero-allocation verifier for real-time audio hot paths
// ============================================================================

struct CountingAllocator;

thread_local! {
    static TRACK_ALLOCS: Cell<bool> = const { Cell::new(false) };
}
static RT_ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TRACK_ALLOCS.with(|active| {
            if active.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        TRACK_ALLOCS.with(|active| {
            if active.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        TRACK_ALLOCS.with(|active| {
            if active.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOC: CountingAllocator = CountingAllocator;

fn measure_rt_allocs<F: FnOnce()>(f: F) -> usize {
    RT_ALLOC_COUNT.store(0, Ordering::SeqCst);
    TRACK_ALLOCS.with(|active| active.set(true));
    f();
    TRACK_ALLOCS.with(|active| active.set(false));
    RT_ALLOC_COUNT.load(Ordering::SeqCst)
}

#[test]
fn pipewire_backend_lifecycle_and_virtual_mic_node_smoke() {
    let mut backend = PipeWireBackend::new();
    assert_eq!(backend.watchdog_status(), WatchdogStatus::Active);
    assert!(!backend.silent_zero_mic_detected());

    let mut ctrl = backend
        .take_mixer_control()
        .expect("internal mixer control should be available");
    assert!(ctrl
        .cmd_tx
        .try_push(MixerCommand::SetBusGain {
            bus: BusId::Monitor,
            gain_db: -3.0,
            muted: false,
        })
        .is_ok());

    let config = AudioBackendConfig {
        virtual_mic_name: "KlipDeck Virtual Mic".to_string(),
        loopback_target: Some("Discord".to_string()),
        ..AudioBackendConfig::default()
    };

    if is_pipewire_available() {
        backend
            .start(config)
            .expect("PipeWireBackend::start should succeed when PipeWire daemon is running");

        std::thread::sleep(Duration::from_millis(200));

        let inputs = backend
            .list_input_devices()
            .expect("list_input_devices should succeed with running PipeWire daemon");
        let vmic = inputs
            .iter()
            .find(|d| d.name == "KlipDeck Virtual Mic" || d.id == "KlipDeck Virtual Mic")
            .expect("KlipDeck Virtual Mic node should be visible in PipeWire registry");
        assert!(vmic.is_virtual);
        assert_eq!(vmic.channels, INTERNAL_CHANNELS);

        // Drop must cleanly tear down all PipeWire nodes, leaving zero orphaned nodes.
        drop(backend);
        std::thread::sleep(Duration::from_millis(150));

        let probe = PipeWireBackend::new();
        let after_inputs = probe
            .list_input_devices()
            .expect("list_input_devices after drop");
        assert!(
            !after_inputs
                .iter()
                .any(|d| d.name == "KlipDeck Virtual Mic" || d.id == "KlipDeck Virtual Mic"),
            "virtual mic node must be completely removed on Drop"
        );
    } else {
        assert!(matches!(
            backend.list_input_devices(),
            Err(BackendError::DeviceUnavailable(_))
        ));
        assert!(matches!(
            backend.list_output_devices(),
            Err(BackendError::DeviceUnavailable(_))
        ));
        assert!(matches!(
            backend.start(config),
            Err(BackendError::DeviceUnavailable(_))
        ));
        assert!(backend.stop().is_ok());
        drop(backend);
    }
}

#[test]
fn watchdog_fallback_transitions_and_dummy_clock_keep_mixer_alive() {
    let wd = CallbackWatchdog::new(DEFAULT_WATCHDOG_STALL_MS);
    wd.record_heartbeat_at(1_000_000_000);
    assert_eq!(
        evaluate_watchdog_transition(&wd, 1_450_000_000, None),
        WatchdogStatus::Active
    );

    // >500 ms stall triggers FallbackDummyClock.
    assert_eq!(
        evaluate_watchdog_transition(&wd, 1_510_000_000, None),
        WatchdogStatus::FallbackDummyClock
    );

    // Hot-rebind grace period holds Rebinding until deadline, then reverts on timeout.
    wd.begin_rebind();
    assert_eq!(
        evaluate_watchdog_transition(&wd, 1_600_000_000, Some(2_000_000_000)),
        WatchdogStatus::Rebinding
    );
    assert_eq!(
        evaluate_watchdog_transition(&wd, 2_000_000_001, Some(2_000_000_000)),
        WatchdogStatus::FallbackDummyClock
    );

    // Recovered audio callback transitions immediately back to Active.
    wd.record_heartbeat_at(2_010_000_000);
    assert_eq!(
        evaluate_watchdog_transition(&wd, 2_050_000_000, None),
        WatchdogStatus::Active
    );

    // Dummy silent clock keeps AudioMixer voices, fades, and telemetry alive during fallback.
    let (mut mixer, mut ctrl) = AudioMixer::new_pair();
    mixer.set_denoiser_enabled(false);
    let mut clock = DummySilentClock::new();

    let clip: Arc<[f32]> = Arc::from(vec![0.5_f32; 48_000 * 2]);
    assert!(ctrl
        .cmd_tx
        .try_push(MixerCommand::TriggerVoice(TriggerVoicePayload {
            pad_hash: hash_id("fallback_sfx"),
            choke_hash: None,
            bus: PadBus::Sfx,
            mode: PlayMode::Hold,
            gain_linear: 1.0,
            header_interleaved: Arc::clone(&clip),
            tail_consumer: None,
            tail_finished: None,
            loop_start_frame: None,
            loop_end_frame: None,
        }))
        .is_ok());

    clock.step_10ms(&mut mixer);
    assert_eq!(ctrl.telemetry.active_voices.load(Ordering::Acquire), 1);
    assert!(f32::from_bits(ctrl.telemetry.sfx_peak_l_bits.load(Ordering::Acquire)) > 0.1);

    assert!(ctrl.cmd_tx.try_push(MixerCommand::PanicStopAll).is_ok());
    // 5 ms de-click fade finishes within one 10 ms (480-frame) dummy clock tick.
    clock.step_10ms(&mut mixer);
    assert_eq!(ctrl.telemetry.active_voices.load(Ordering::Acquire), 0);
}

#[test]
fn zero_alloc_audio_callback_paths_across_rates_clipper_and_silent_zero_detector() {
    let mut hfp_16k = BoundaryResampler::new(16_000, INTERNAL_SAMPLE_RATE_HZ, 1, 1.05)
        .expect("16 kHz mono HFP boundary resampler");
    let mut usb_96k = BoundaryResampler::new(96_000, INTERNAL_SAMPLE_RATE_HZ, 2, 1.05)
        .expect("96 kHz stereo boundary resampler");
    let mut app_441 = BoundaryResampler::new(44_100, INTERNAL_SAMPLE_RATE_HZ, 2, 1.05)
        .expect("44.1 kHz stereo app resampler");

    let (mut mixer, _ctrl) = AudioMixer::new_pair();
    mixer.set_denoiser_enabled(false);
    let detector = SilentZeroDetector::new(SILENT_ZERO_FRAMES_THRESHOLD);
    let (mut clipper, mut clipper_tap) = LiveClipper::with_lockfree_tap();
    let mut dummy_clock = DummySilentClock::new();

    let mono_16k_in = vec![0.15_f32; 160]; // 10 ms @ 16 kHz mono
    let stereo_96k_zeros = vec![0.0_f32; 960 * 2]; // 10 ms @ 96 kHz stereo
    let stereo_441_app = vec![0.25_f32; 441 * 2]; // 10 ms @ 44.1 kHz stereo

    let mut mic_48k = [0.0_f32; 1024 * 2];
    let mut vmic_48k = [0.0_f32; 1024 * 2];
    let mut mon_48k = [0.0_f32; 1024 * 2];

    let allocs = measure_rt_allocs(|| {
        hfp_16k.process_interleaved(&mono_16k_in, |stereo_48k| {
            let n = stereo_48k.len().min(mic_48k.len());
            if let (Some(src), Some(dst)) = (stereo_48k.get(..n), mic_48k.get_mut(..n)) {
                dst.copy_from_slice(src);
                detector.observe_stereo_block(src);
                mixer.process_block(
                    dst,
                    &mut vmic_48k[..n],
                    &mut mon_48k[..n],
                );
            }
        });

        usb_96k.process_interleaved(&stereo_96k_zeros, |stereo_48k| {
            detector.observe_stereo_block(stereo_48k);
        });

        app_441.process_interleaved(&stereo_441_app, |stereo_48k| {
            clipper_tap.push_interleaved(stereo_48k);
        });

        dummy_clock.step_10ms(&mut mixer);
    });

    assert_eq!(
        allocs, 0,
        "real-time audio callback hot paths must perform zero heap allocations/deallocations"
    );

    // Feed 500 ms of exact 0.0 digital silence at 48 kHz stereo and confirm detection.
    let mut passthrough =
        BoundaryResampler::new(INTERNAL_SAMPLE_RATE_HZ, INTERNAL_SAMPLE_RATE_HZ, 2, 1.0)
            .expect("48 kHz passthrough");
    let zeros_48k = vec![0.0_f32; 480 * 2];
    let zero_allocs = measure_rt_allocs(|| {
        for _ in 0..50 {
            passthrough.process_interleaved(&zeros_48k, |s| detector.observe_stereo_block(s));
        }
    });
    assert_eq!(zero_allocs, 0);
    assert!(detector.is_detected());

    // Confirm app loopback frames reached LiveClipper lock-free tap.
    // Feed one more block so Async resampler flushes initial window.
    app_441.process_interleaved(&stereo_441_app, |stereo_48k| {
        clipper_tap.push_interleaved(stereo_48k);
    });
    assert!(clipper.drain_tap() > 0);
    assert!(clipper.buffered_frames() > 0);
}
