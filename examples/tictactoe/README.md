# Tic-tac-toe: a driver of its own and an agent that plays

`tictactoe` is a driver that runs as a separate process, written as anyone outside the project would: a crate with one binary that only uses `grusmi-abi`, `grusmi-hal` and `grusmi-driver`. `tictactoe.grus` gives an agent an objective, the game and a limit:

```
Program tictactoe
Goal: win without breaking the rules

Start a new game
Agent using game to play, up to 20 actions and 10 minutes, as one of won, lost, draw, into result:
  Play tic-tac-toe as X until the game is over.
  Look at the board before every move.
  A refused move does not count: choose one of the free cells.
Look at the board, into board
Tell the operator {board}
Return result
```

The model looks at the board, decides, plays and repeats. Each call to `look` or `place` spends an action, also the refused ones. When it runs out it has one last turn to close, and if it does not, the line fails with `the agent used its 20 actions`.

## The game

| Operation | Class | Mode | Phrase |
|---|---|---|---|
| `game.look` | observe | | `Look at the board` |
| `game.place` | change | `play` | `Place a mark in {cell}` |
| `game.start` | change | | `Start a new game` |

- The agent plays X and starts. The cells go from 1 to 9.
- The rival always plays the same way: it wins if it can, blocks if it must and otherwise takes the first free cell of a fixed list. It can be beaten.
- An illegal move changes nothing and says what is possible: `cell 5 is taken; the free cells are 4, 6, 7, 8, 9`.
- There is one game per node, and it lives in the memory of the driver.

Looking needs no mode. `game to play` adds `game.place`. `game.start` declares no mode, so only a line of the program can use it: an agent that is losing cannot start again.

## Install it

You need `grusmi`, `grusmid` and `grusmi-launcher` in the same folder: see [Install](https://grusmi.com/install/). The binary of the driver has to be static, because it runs without access to the files of the machine. From the root of the repository:

```sh
cargo build --release --target x86_64-unknown-linux-musl -p tictactoe
mkdir -p ~/grusmi-drivers/tictactoe
cp target/x86_64-unknown-linux-musl/release/tictactoe ~/grusmi-drivers/tictactoe/
~/grusmi-drivers/tictactoe/tictactoe --manifest > ~/grusmi-drivers/tictactoe/driver.toml
grusmi driver install ~/grusmi-drivers/tictactoe
grusmi node add examples/tictactoe/game.toml
grusmi run examples/tictactoe/tictactoe.grus
```

`grusmi run` also needs a model node. The last three commands show what you approve and ask.

While it plays, `grusmi run` shows its last moves and how many actions it has left. `grusmi job trace <n>` lists them all:

```
    action game.place cell 5: refused · 17 left
    action game.place cell 9: done · 16 left
```

## Try it without the driver

`tictactoe.test.toml` declares the operations of the game and what they answer in each case, so there is nothing to install:

```sh
grusmi test examples/tictactoe
```

It tests the program, not the game. `tests/cases.rs` checks that the operations declared there are those of the driver.

## A game without a model

The three operations have a phrase, so a program can also play line by line:

```
Program by-hand

Start a new game
Place a mark in "1"
Place a mark in "9"
Place a mark in "7"
Place a mark in "8"
Look at the board, into board
Return board
```

Save it as `by-hand.grus` and run it with `grusmi run by-hand.grus`. It ends like this:

```
 X | 2 | O
---+---+---
 O | O | 6
---+---+---
 X | X | X
The game is over: you won.
```

## Files

| File | What it is |
|---|---|
| `tictactoe.grus` | The program |
| `tictactoe.test.toml` | Its cases, for `grusmi test`, with the driver simulated |
| `game.toml` | The node, for `grusmi node add` |
| `src/board.rs` | The rules and the rival |
| `src/lib.rs` | The manifest and the operations |
| `src/main.rs` | The process. With `--manifest` it writes the `driver.toml` of the package |
| `tests/` | The rules, the cases, the contract and a whole game inside the isolation |
