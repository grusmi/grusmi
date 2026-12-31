# Rain alert: a command decides whether to warn

`rain-alert.grus` reads a forecast with its type and, only if it is going to rain, asks a model for a warning and sends it to the team:

```
Program rain-alert
Goal: warn the team when outdoor work is at risk
Input city (public): one of caracas, lima, madrid

Run forecast for {city}, as a forecast with rain from 0 to 100 and wind (number), into forecast
If forecast rain is 60 or more:
  Write a short warning for the team about {forecast}, into warning
  Send {warning} to team@example.com
Return forecast
```

`forecast` is a command of the operator that writes an object such as `{"rain": 80, "wind": 24.5}`. `as` reads it with that type: if a field is missing or a number is out of range, the line fails and nobody decides with broken data.

The kernel does `Send`, without a model. The recipient is written in the line: the model writes the warning, but does not choose who gets it.

## Where the forecast comes from

From a table inside the image, `image/forecasts.csv`. A box has no network, so a command cannot ask a service. For real data, get it in the program with `Fetch` and give it to the command.

## Try it without a model, Podman or mail

```sh
grusmi test examples/rain-alert
```

## Run it

You need a model node and a mail account with SMTP over TLS from the first byte, usually on port 465. `STARTTLS` is not supported.

1. Build the image and add the command and the mail key to your configuration. The key is read from a file:

   ```sh
   image="$(podman build --quiet examples/rain-alert/image)"
   sed "s/<image>/$image/" examples/rain-alert/commands.toml >> ~/.config/grusmi/daemon.toml
   printf '\n[secrets.smtp]\nfrom_file = "%s"\n' "$HOME/.config/grusmi/smtp-key" >> ~/.config/grusmi/daemon.toml
   grusmi daemon stop
   grusmi daemon start
   grusmi doctor
   ```

2. Change the server, the sender and the list `to` in `mail.toml`, and the address in `rain-alert.grus`. Then install the driver and the node:

   ```sh
   contrib/package-drivers.sh ~/grusmi-drivers --release
   grusmi driver install ~/grusmi-drivers/mail
   grusmi node add examples/rain-alert/mail.toml
   ```

3. Run the program. The first time it shows what it runs and who it writes to, and asks:

   ```sh
   grusmi run examples/rain-alert/rain-alert.grus --input city=caracas
   ```

With `city=lima` the forecast is dry: the program ends without calling a model or writing to anyone. To run it every morning:

```sh
grusmi program schedule rain-alert --every "day 06:00" --input city=caracas
```

## The mail node

| Setting | What it is |
|---|---|
| `server` | Server and port. Its network permission comes from here, unless the server is in your private network |
| `from` | The address that sends |
| `to` | The addresses that it admits, with commas between them |
| `user` | The user, if it is not `from` |
| `confidential` | `"true"` if it may send confidential data. The program also needs its `Share` line |
| `timeout_secs` | How long it waits for the server, from 1 to 50 seconds |
| `ca_file` | Your own certificate authority, which also goes in `paths` |

A program that writes to an address that is not in `to` cannot be installed. A message is sent only once: if the server does not confirm it, the line fails and says `it may have taken effect`, because it may have arrived.

## An agent that writes

An agent can also send, with the addresses and the limit written in its line:

```
Agent using reports/, mail to send to team@example.com and ana@example.com, up to 20 actions and 2 messages, into notes:
  Read the reports and tell each one what they need to know.
```

The model chooses among those addresses and no other. The limit counts every attempt, also those that failed. If the agent reads something confidential, the program needs a `Share` for each address.

## Files

| File | What it is |
|---|---|
| `rain-alert.grus` | The program |
| `rain-alert.test.toml` | Its cases, for `grusmi test`, with the command and the mail simulated |
| `commands.toml` | The command, for `daemon.toml` |
| `mail.toml` | The mail node, for `grusmi node add` |
| `image/` | The image of the command, with its table |
