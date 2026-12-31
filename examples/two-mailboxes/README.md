# Two mailboxes: one driver, two accounts

`two-mailboxes.grus` writes to the shop from one account and to the family from another:

```
Program two-mailboxes
Goal: tell the shop and the family about the rain
Input forecast (public): the forecast of today

Write one line for the shop about what changes with {forecast}, into notice
Send {notice} to team@example.com about "Rain", using work
Send "Take an umbrella." to ana@example.com about "Rain", using home
```

Each account is a node of the same driver. The node gives its name to the operation: `work.send` and `home.send`. Without `, using work`, the program does not compile, because two nodes offer `Send`.

## Try it without a model or mail

```sh
grusmi test examples/two-mailboxes
```

## Run it

You need a model node and two mail accounts with SMTP over TLS from the first byte, usually on port 465. `STARTTLS` is not supported.

1. Save the key of each account in a file that only you can read, and name both in `~/.config/grusmi/daemon.toml`:

   ```toml
   [secrets.work-mail]
   from_file = "/home/you/.config/grusmi/work-mail-key"

   [secrets.home-mail]
   from_file = "/home/you/.config/grusmi/home-mail-key"
   ```

2. Change the servers, the senders and the lists `to` in `work.toml` and `home.toml`, and the addresses in `two-mailboxes.grus`. Then restart the daemon, install the driver and add both nodes:

   ```sh
   grusmi daemon stop
   grusmi daemon start
   contrib/package-drivers.sh ~/grusmi-drivers --release
   grusmi driver install ~/grusmi-drivers/mail
   grusmi node add examples/two-mailboxes/work.toml
   grusmi node add examples/two-mailboxes/home.toml
   ```

3. Run the program. Before you approve it, `through` shows the account behind each node:

   ```sh
   grusmi run examples/two-mailboxes/two-mailboxes.grus --input forecast="rain from ten to six"
   ```

## What the approval ties

The approval covers the driver, the settings and the names of the secrets of each node. If `work` becomes another account, the program does not run until you approve the change. If you remove `work`, its line fails: it never leaves from `home`.

The value of a secret is not part of it. If you put the key of another account in the same file, nobody asks you again.

## An agent with both accounts

```
Agent using work to send to team@example.com, home to send to ana@example.com, up to 6 actions and 2 messages:
  Tell the team what changes at the shop, and Ana what to wear: {forecast}
```

## Files

| File | What it is |
|---|---|
| `two-mailboxes.grus` | The program |
| `two-mailboxes.test.toml` | Its cases, for `grusmi test`, with both accounts simulated |
| `work.toml`, `home.toml` | The two nodes, for `grusmi node add` |
