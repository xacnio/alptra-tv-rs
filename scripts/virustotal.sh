#!/usr/bin/env bash
# Uploads the given files to VirusTotal (free API: 4 requests/min) and writes accepted SHA-256s to $VT_OK.
# Never fails the release; a skipped file just gets no link.
set -u
: "${VT_OK:?}"
: > "$VT_OK"
if [ -z "${VT_API_KEY:-}" ]; then
  echo "::warning::VT_API_KEY is not set: no VirusTotal scans"
  exit 0
fi
first=1
for f in "$@"; do
  [ $first = 1 ] || sleep 31
  first=0
  sum=$(sha256sum "$f" | cut -d' ' -f1)
  url=$(curl -fsS --max-time 60 -H "x-apikey: $VT_API_KEY" https://www.virustotal.com/api/v3/files/upload_url | sed -n 's/.*"data": *"\([^"]*\)".*/\1/p') || {
    echo "::warning::VirusTotal: no upload URL for $(basename "$f")"; continue; }
  host=$(printf '%s' "$url" | sed -n 's#^https://\([A-Za-z0-9.-]*\)/.*#\1#p')
  case "$host" in
    virustotal.com|*.virustotal.com|storage.googleapis.com) ;;
    *) echo "::warning::VirusTotal: the file would go to '${host:-?}', not VirusTotal; skipped"; continue;;
  esac
  # Large files go to the one-off upload URL (650 MB limit).
  if curl -fsS --max-time 1800 -H "x-apikey: $VT_API_KEY" -F "file=@$f" "$url" > /dev/null; then
    echo "$sum" >> "$VT_OK"
    echo "VirusTotal: $(basename "$f") https://www.virustotal.com/gui/file/$sum"
  else
    echo "::warning::VirusTotal: upload of $(basename "$f") failed"
  fi
done
exit 0
