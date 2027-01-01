# Meeting brief: a server that asks you to sign in

`meeting-brief.grus` looks a topic up in your Notion and writes what was decided and what is still open:

```
Program meeting-brief
Goal: prepare a meeting with what your notes already say
Input topic (public): what the meeting is about

Look up {topic} in mcp.notion.com, into pages
Write what was decided about {topic}, what is still open and who has to answer, with only what {pages} says, into brief
Return brief
```

Notion does not take a key. It asks a person to sign in, and Grusmi keeps that session. No program and no model sees its keys.

**Nobody has run this against Notion yet.** It passes its tests with the server simulated, and signing in works against a local test server. The steps below are the ones to try with an account.

## Try it without an account, a model or network

```sh
grusmi test examples/meeting-brief
```

## Run it

You need a model node that takes confidential data: your notes are confidential.

1. Install the bridge once. It serves every MCP server:

   ```sh
   contrib/package-drivers.sh ~/grusmi-drivers --release
   grusmi driver install ~/grusmi-drivers/mcp
   ```

2. Sign in. Only a person can do it, in a terminal:

   ```sh
   grusmi session start notion --mcp https://mcp.notion.com/mcp
   ```

   It shows where you sign in, with which permissions, and asks. Then it prints an address for your browser. If the browser is in another machine, its last page does not load: copy the address of that page and paste it in the terminal.

3. See the tools that your account has. This calls none of them:

   ```sh
   grusmi node draft notion --mcp https://mcp.notion.com/mcp --session notion
   ```

4. Write the node with the search tool only. Its documentation calls it `notion-search`; use the name that the list shows:

   ```sh
   grusmi node draft notion --mcp https://mcp.notion.com/mcp --session notion --tool notion-search > notion.toml
   ```

5. Correct the operation until it says this, and remove the line `suggested`. Leave `fingerprint`, `hints` and `text_fingerprint` as the draft wrote them:

   ```toml
   name = "search"
   class = "observe"
   mode = "search"
   phrase = "Look up {query} in {site}"
   to = "site"
   arguments = { query = "{query}" }
   ```

6. Add the node and run the program:

   ```sh
   grusmi node add notion.toml
   grusmi run examples/meeting-brief/meeting-brief.grus --input topic="the new oven"
   ```

## When the session ends

The line fails before it sends anything, and says what to run:

```
your session notion ended: sign in again with grusmi session start notion
```

A schedule does not start at all. `grusmi inbox` tells it once, whatever the number of programs.

Sign in with the same account and everything goes on. With another account, the node and its programs ask for your approval again: the same line would read the notes of someone else.

## Stop using it

```sh
grusmi node remove notion
grusmi session end notion
```

The second command closes the session in the server too, when the server allows it. If not, it says so: close it in the settings of your account.

## Files

| File | What it is |
|---|---|
| `meeting-brief.grus` | The program |
| `meeting-brief.test.toml` | Its cases, for `grusmi test`, with the server simulated |
