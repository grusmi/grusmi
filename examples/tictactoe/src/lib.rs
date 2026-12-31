#![deny(clippy::print_stdout)]

mod board;

use std::sync::{Mutex, MutexGuard, PoisonError};

use grusmi_abi::Confidentiality;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_hal::{BoxFuture, DeviceCall, DeviceDriver, Driver, DriverError};
use serde_json::{Value, json};

pub use board::{Board, Outcome};

const LOOK: &str = "game.look";
const PLACE: &str = "game.place";
const START: &str = "game.start";

#[derive(Debug, Default)]
pub struct Game {
    board: Mutex<Board>,
}

fn op(name: &str, phrase: &str, description: &str, class: OpClass) -> OpSpec {
    OpSpec {
        returns: None,
        name: name.to_owned(),
        description: description.to_owned(),
        parameters: json!({ "type": "object", "properties": {}, "required": [] }),
        confidentiality: Confidentiality::Public,
        exports: false,
        effects: class != OpClass::Observe,
        class,
        mode: None,
        destinations: Vec::new(),
        phrases: vec![phrase.to_owned()],
    }
}

pub fn game_manifest() -> Manifest {
    Manifest {
        driver: "example.tictactoe".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![
            op(
                LOOK,
                "Look at the board",
                "Show the board, the free cells and, when the game is over, who won",
                OpClass::Observe,
            ),
            OpSpec {
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "cell": {
                            "type": "string",
                            "description": "The number of a free cell, from 1 to 9"
                        }
                    },
                    "required": ["cell"]
                }),
                mode: Some("play".to_owned()),
                ..op(
                    PLACE,
                    "Place a mark in {cell}",
                    "Place your X in a free cell; the rival answers with an O",
                    OpClass::Change,
                )
            },
            op(
                START,
                "Start a new game",
                "Clear the board and start again",
                OpClass::Change,
            ),
        ],
    }
}

fn cell_of(arguments: &Value) -> Result<String, String> {
    match arguments.get("cell") {
        Some(Value::String(cell)) => Ok(cell.clone()),
        Some(Value::Number(cell)) => Ok(cell.to_string()),
        _ => Err("write the number of a free cell in `cell`, from 1 to 9".to_owned()),
    }
}

impl Game {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn place(&self, arguments: &Value) -> Result<String, String> {
        let cell = cell_of(arguments)?;
        let mut board = self.board();
        let answer = board
            .play(&cell)?
            .map(|rival| format!(" The rival placed O in {rival}."))
            .unwrap_or_default();
        Ok(format!("You placed X in {}.{answer}\n{board}", cell.trim()))
    }

    fn start(&self) -> String {
        let mut board = self.board();
        *board = Board::default();
        board.to_string()
    }
}

impl Driver for Game {
    fn describe(&self) -> Manifest {
        game_manifest()
    }
}

impl DeviceDriver for Game {
    fn call<'a>(&'a self, call: &'a DeviceCall) -> BoxFuture<'a, Result<String, DriverError>> {
        Box::pin(async move {
            match call.op.as_str() {
                LOOK => Ok(self.board().to_string()),
                PLACE => self
                    .place(&call.arguments)
                    .map_err(|reason| DriverError::Permanent { reason }),
                START => Ok(self.start()),
                _ => Err(DriverError::UnknownOperation {
                    op: call.op.clone(),
                }),
            }
        })
    }
}
