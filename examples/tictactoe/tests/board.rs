use std::collections::BTreeSet;

use tictactoe::{Board, Outcome};

fn after(moves: &[&str]) -> Board {
    let mut board = Board::default();
    for cell in moves {
        board
            .play(cell)
            .unwrap_or_else(|error| panic!("{moves:?}: {error}"));
    }
    board
}

#[test]
fn an_empty_board_shows_its_free_cells() {
    assert_eq!(
        Board::default().to_string(),
        " 1 | 2 | 3\n---+---+---\n 4 | 5 | 6\n---+---+---\n 7 | 8 | 9\nYou are X. Free cells: 1, 2, 3, 4, 5, 6, 7, 8, 9."
    );
}

#[test]
fn the_rival_answers_every_move() {
    let mut board = Board::default();
    assert_eq!(board.play("1"), Ok(Some(5)));
    assert_eq!(
        board.to_string(),
        " X | 2 | 3\n---+---+---\n 4 | O | 6\n---+---+---\n 7 | 8 | 9\nYou are X. Free cells: 2, 3, 4, 6, 7, 8, 9."
    );
}

#[test]
fn the_rival_blocks_a_line_and_completes_its_own() {
    let mut board = after(&["1"]);
    assert_eq!(board.play("2"), Ok(Some(3)));
    assert_eq!(board.play("4"), Ok(Some(7)));
    assert_eq!(board.outcome(), Some(Outcome::Lost));
}

#[test]
fn an_illegal_move_says_what_is_possible_and_changes_nothing() {
    let mut board = after(&["1"]);
    let before = board.clone();
    for (cell, message) in [
        (
            "1",
            "cell 1 is taken; the free cells are 2, 3, 4, 6, 7, 8, 9",
        ),
        (
            "5",
            "cell 5 is taken; the free cells are 2, 3, 4, 6, 7, 8, 9",
        ),
        (
            "0",
            "there is no cell `0`; the free cells are 2, 3, 4, 6, 7, 8, 9",
        ),
        (
            "10",
            "there is no cell `10`; the free cells are 2, 3, 4, 6, 7, 8, 9",
        ),
        (
            "center",
            "there is no cell `center`; the free cells are 2, 3, 4, 6, 7, 8, 9",
        ),
    ] {
        assert_eq!(board.play(cell), Err(message.to_owned()));
        assert_eq!(board, before);
    }
}

#[test]
fn a_finished_game_admits_no_move() {
    let mut board = after(&["1", "2", "4"]);
    let before = board.clone();
    assert_eq!(
        board.play("6"),
        Err("the game is over: you lost; no more moves are possible".to_owned())
    );
    assert_eq!(board, before);
}

#[test]
fn the_winning_move_gets_no_answer() {
    let mut board = after(&["1", "9", "7"]);
    let answered = board.play("4").or_else(|_| board.play("8"));
    assert_eq!(answered, Ok(None));
    assert_eq!(board.outcome(), Some(Outcome::Won));
    assert!(board.to_string().ends_with("The game is over: you won."));
}

fn explore(board: &Board, found: &mut BTreeSet<Outcome>) {
    if let Some(outcome) = board.outcome() {
        found.insert(outcome);
        return;
    }
    let free = board.free();
    assert!(!free.is_empty());
    for cell in free {
        let mut next = board.clone();
        next.play(&cell.to_string()).unwrap();
        let mut again = board.clone();
        again.play(&cell.to_string()).unwrap();
        assert_eq!(next, again);
        assert!(next.free().len() < board.free().len());
        explore(&next, found);
    }
}

#[test]
fn every_game_ends_and_can_end_in_every_way() {
    let mut found = BTreeSet::new();
    explore(&Board::default(), &mut found);
    assert_eq!(
        found,
        BTreeSet::from([Outcome::Won, Outcome::Lost, Outcome::Draw])
    );
}
