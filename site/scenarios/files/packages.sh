set -euo pipefail
files="$HOME/.site/scenarios/files"
mkdir -p "$HOME/shop" "$HOME/publisher"
cp -r "$files/polite-reply" "$files/slack-driver" "$HOME/publisher/"
mkdir "$HOME/publisher/slack-driver/x86_64-linux"
mv "$HOME/publisher/slack-driver/driver.toml" "$HOME/publisher/slack-driver/x86_64-linux/"
cp "$HOME/drivers/tictactoe/tictactoe" "$HOME/publisher/slack-driver/x86_64-linux/slack"
