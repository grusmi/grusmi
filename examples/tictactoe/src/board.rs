use std::fmt;

const LINES: [[usize; 3]; 8] = [
    [1, 2, 3],
    [4, 5, 6],
    [7, 8, 9],
    [1, 4, 7],
    [2, 5, 8],
    [3, 6, 9],
    [1, 5, 9],
    [3, 5, 7],
];
const RIVAL_PREFERS: [usize; 9] = [5, 1, 3, 7, 9, 2, 4, 6, 8];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Player,
    Rival,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    Won,
    Lost,
    Draw,
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Outcome::Won => "you won",
            Outcome::Lost => "you lost",
            Outcome::Draw => "it is a draw",
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Board {
    marks: [Option<Mark>; 9],
}

fn listed(cells: &[usize]) -> String {
    let cells: Vec<String> = cells.iter().map(usize::to_string).collect();
    cells.join(", ")
}

impl Board {
    fn at(&self, cell: usize) -> Option<Mark> {
        self.marks[cell - 1]
    }

    fn put(&mut self, cell: usize, mark: Mark) {
        self.marks[cell - 1] = Some(mark);
    }

    pub fn free(&self) -> Vec<usize> {
        (1..=self.marks.len())
            .filter(|cell| self.at(*cell).is_none())
            .collect()
    }

    fn has_a_line(&self, mark: Mark) -> bool {
        LINES
            .iter()
            .any(|line| line.iter().all(|cell| self.at(*cell) == Some(mark)))
    }

    pub fn outcome(&self) -> Option<Outcome> {
        if self.has_a_line(Mark::Player) {
            Some(Outcome::Won)
        } else if self.has_a_line(Mark::Rival) {
            Some(Outcome::Lost)
        } else {
            self.free().is_empty().then_some(Outcome::Draw)
        }
    }

    pub fn play(&mut self, cell: &str) -> Result<Option<usize>, String> {
        if let Some(outcome) = self.outcome() {
            return Err(format!(
                "the game is over: {outcome}; no more moves are possible"
            ));
        }
        let free = self.free();
        let chosen = cell
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|number| (1..=self.marks.len()).contains(number));
        let problem = match chosen {
            Some(number) if free.contains(&number) => {
                self.put(number, Mark::Player);
                return Ok(self.answer());
            }
            Some(number) => format!("cell {number} is taken"),
            None => format!("there is no cell `{cell}`"),
        };
        Err(format!("{problem}; the free cells are {}", listed(&free)))
    }

    fn answer(&mut self) -> Option<usize> {
        if self.outcome().is_some() {
            return None;
        }
        let cell = self
            .completing(Mark::Rival)
            .or_else(|| self.completing(Mark::Player))
            .or_else(|| {
                RIVAL_PREFERS
                    .into_iter()
                    .find(|cell| self.at(*cell).is_none())
            })?;
        self.put(cell, Mark::Rival);
        Some(cell)
    }

    fn completing(&self, mark: Mark) -> Option<usize> {
        self.free().into_iter().find(|cell| {
            let mut next = self.clone();
            next.put(*cell, mark);
            next.has_a_line(mark)
        })
    }
}

impl fmt::Display for Board {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rows: Vec<String> = [[1, 2, 3], [4, 5, 6], [7, 8, 9]]
            .iter()
            .map(|row| {
                let cells = row.map(|cell| match self.at(cell) {
                    Some(Mark::Player) => "X".to_owned(),
                    Some(Mark::Rival) => "O".to_owned(),
                    None => cell.to_string(),
                });
                format!(" {}", cells.join(" | "))
            })
            .collect();
        writeln!(f, "{}", rows.join("\n---+---+---\n"))?;
        match self.outcome() {
            Some(outcome) => write!(f, "The game is over: {outcome}."),
            None => write!(f, "You are X. Free cells: {}.", listed(&self.free())),
        }
    }
}
