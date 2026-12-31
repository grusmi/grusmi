set -euo pipefail
files="$HOME/.site/scenarios/files"
CTL="$CTL" bash "$files/mail.sh"
authority="$HOME/.config/grusmi/ca.pem"
for node in work home; do
  sed -e 's/^server = .*/server = "localhost:8465"/' -e "s/\"$node-mail\"/\"smtp\"/" \
    "$HOME/examples/two-mailboxes/$node.toml" >"$HOME/$node.toml"
  sed -i "s|^\[settings\]|paths = [\"$authority\"]\n\n&\nca_file = \"$authority\"|" "$HOME/$node.toml"
done
