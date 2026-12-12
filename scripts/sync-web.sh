```bash
#!/usr/bin/env bash
set -euo pipefail
OUT="../klipdeck-web-sync.zip"
rm -f "$OUT"
zip -r "$OUT" . \
  -x "target/*" "src-tauri/target/*" "node_modules/*" ".git/*" \
     "dist/*" "apps/*/dist/*" "packages/*/dist/*" \
     "qa-screenshots/*" "local-audio-cache/*" ".dev-data/*" \
     ".env" ".env.*" "*.log" "*.sqlite" "*.db" "*.wav" "*.mp3" "*.ogg" "*.flac"
echo "Created clean sync bundle: $OUT ($(du -h "$OUT" | cut -f1))"
