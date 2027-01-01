set -euo pipefail
files="$HOME/.site/scenarios/files"
bash "$files/prepare.sh" start
python3 "$files/tracker.py" "$HOME/changed" >"$HOME/tracker.log" 2>&1 &
sleep 0.5
