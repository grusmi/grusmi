use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use grusmi_abi::{LineTable, Step, Unit, is_by_others, join_with, misplaced_in_a_loop};

use crate::CompileError;
use crate::allows::{Allow, Asked, check_allows};
use crate::body::Scope;
use crate::calls::{Call, path_of, uses_parts, uses_parts_by_others};
use crate::chooser::Chooser;
use crate::header::program_name;
use crate::lines::{Line, count_lines};
use crate::link::{Linking, Names, fresh};
use crate::parts::{MOST_LINES, Part, Returned, read_part};
use crate::phrases::Phrases;
use crate::types::accepts;

pub(crate) struct Linker<'p> {
    phrases: &'p Phrases,
    program: String,
    names_files: bool,
    has_parts_by_others: bool,
    state: RefCell<State>,
}

struct State {
    taken: BTreeSet<String>,
    read: BTreeMap<String, Rc<Part>>,
    units: Vec<Unit>,
    asked: Vec<Asked>,
    allowed: Vec<Allow>,
}

impl<'p> Linker<'p> {
    pub(crate) fn new(phrases: &'p Phrases, source: &str, taken: BTreeSet<String>) -> Linker<'p> {
        let program = program_name(source).unwrap_or_default().to_owned();
        Linker {
            phrases,
            names_files: uses_parts(source),
            has_parts_by_others: uses_parts_by_others(source),
            state: RefCell::new(State {
                taken,
                read: BTreeMap::new(),
                units: vec![Unit {
                    file: program.clone(),
                    after: 0,
                    lines: count_lines(source),
                    gets: Vec::new(),
                    gives: None,
                }],
                asked: Vec::new(),
                allowed: Vec::new(),
            }),
            program,
        }
    }

    pub(crate) fn has_parts_by_others(&self) -> bool {
        self.has_parts_by_others
    }

    pub(crate) fn has_joined(&self) -> bool {
        self.state.borrow().units.len() > 1
    }

    pub(crate) fn table(&self) -> LineTable {
        if self.has_joined() {
            LineTable::new(self.state.borrow().units.clone())
        } else {
            LineTable::default()
        }
    }

    pub(crate) fn allow(&self, allows: &[Allow]) {
        self.state.borrow_mut().allowed = allows.to_vec();
    }

    fn chooser_for(&self, name: &str) -> Option<Chooser> {
        let state = self.state.borrow();
        let allowed = state.allowed.iter().filter(|allow| allow.part == name);
        let permissions = allowed.map(|allow| allow.permission.clone()).collect();
        is_by_others(name).then(|| Chooser::allowed(permissions))
    }

    pub(crate) fn check_allows(&self, allows: &[Allow]) -> Result<(), CompileError> {
        check_allows(allows, &self.state.borrow().asked)
    }

    pub(crate) fn placed(&self, error: CompileError) -> CompileError {
        if error.file.is_some() || self.program.is_empty() || !self.names_files {
            return error;
        }
        let table = LineTable::new(self.state.borrow().units.clone());
        let found = table.find(error.line);
        let (file, line) = found.unwrap_or((&self.program, error.line));
        CompileError {
            file: Some(file.to_owned()),
            line,
            message: error.message,
        }
    }

    fn part(&self, name: &str) -> Result<Rc<Part>, CompileError> {
        if let Some(part) = self.state.borrow().read.get(name) {
            return Ok(Rc::clone(part));
        }
        let source = self.phrases.part(name).unwrap_or_default();
        let chooser = self.chooser_for(name);
        let part = read_part(name, source, self.phrases, chooser.as_ref()).map_err(|error| {
            let undecided = chooser.as_ref().map(Chooser::undecided);
            let told = undecided.and_then(|nodes| self.ways_to_allow(name, source, &nodes));
            let message = told.unwrap_or(error.message);
            CompileError { message, ..error }.within(name)
        })?;
        let part = Rc::new(part);
        let mut state = self.state.borrow_mut();
        state.read.insert(name.to_owned(), Rc::clone(&part));
        Ok(part)
    }

    fn ways_to_allow(&self, name: &str, source: &str, nodes: &[String]) -> Option<String> {
        let asked_with = |node: &String| {
            let chooser = Chooser::preferring(node);
            let part = read_part(name, source, self.phrases, Some(&chooser)).ok()?;
            Some(part.asked.into_iter().map(|asked| asked.allow).collect())
        };
        let ways: Vec<Vec<String>> = nodes.iter().map(asked_with).collect::<Option<_>>()?;
        let is_common = |line: &String| ways.iter().all(|way| way.contains(line));
        let own = |way: &Vec<String>| {
            let lines = way.iter().filter(|line| !is_common(line)).cloned();
            lines.collect::<Vec<String>>().join("\n")
        };
        let own: Vec<String> = ways.iter().map(own).collect();
        (!own.is_empty()).then(|| {
            format!(
                "{} offer this action, and the header of the program chooses one with Allow; add:\n{}",
                join_with(nodes, "and"),
                own.join("\nor:\n")
            )
        })
    }

    pub(crate) fn join(
        &self,
        call: &Call<'_>,
        line: &Line,
        scope: &mut Scope<'_>,
    ) -> Result<Vec<Step>, CompileError> {
        let refuse = |message: String| CompileError::new(line.number, message);
        let name = call.part;
        if name == self.program {
            return Err(refuse(format!(
                "{name} is also the name of the program: give the file of the part another name"
            )));
        }
        let part = self.part(name)?;
        if scope.is_in_a_loop()
            && let Some((inner, word)) = misplaced_in_a_loop(&part.body)
        {
            return Err(refuse(format!(
                "{word} cannot go inside a loop, and {name} has it on line {inner}"
            )));
        }
        let mut names = given(&part, call, line.number, scope)?;
        let gets: Vec<String> = part
            .inputs
            .iter()
            .filter_map(|input| names.get(&input.name).cloned())
            .collect();
        bind_result(&part, call, &gets, line.number, scope)?;
        if let (Some(returned), Some(into)) = (&part.returned, call.into) {
            names.insert(returned.name.clone(), into.to_owned());
        }
        let mut state = self.state.borrow_mut();
        let after = state.units.iter().map(|unit| unit.lines).sum::<u32>();
        if after.saturating_add(part.lines) > MOST_LINES {
            return Err(refuse(format!(
                "with its parts this program has more than {MOST_LINES} lines"
            )));
        }
        for internal in &part.names {
            if !names.contains_key(internal) {
                let chosen = fresh(internal, &state.taken);
                state.taken.insert(chosen.clone());
                names.insert(internal.clone(), chosen);
            }
        }
        let linking = Linking {
            names: &names,
            after,
        };
        let steps = linking.steps(&part.body);
        state.units.push(Unit {
            file: name.to_owned(),
            after,
            lines: part.lines,
            gets,
            gives: call.into.map(str::to_owned),
        });
        for asked in &part.asked {
            if !state.asked.iter().any(|known| known.allow == asked.allow) {
                state.asked.push(Asked {
                    line: after + asked.line,
                    allow: asked.allow.clone(),
                });
            }
        }
        Ok(steps)
    }
}

fn how_to_use(part: &Part, name: &str) -> String {
    let into = if part.returned.is_some() {
        ", into <name>"
    } else {
        ""
    };
    format!("{}, using {}{into}", part.shown, path_of(name))
}

fn given(
    part: &Part,
    call: &Call<'_>,
    line: u32,
    scope: &Scope<'_>,
) -> Result<Names, CompileError> {
    let refuse = |message: String| CompileError::new(line, message);
    let name = call.part;
    let Some(given) = part.given(call.phrase) else {
        return Err(refuse(format!(
            "this is not the phrase of {name}: write {}, with a variable in each hole",
            how_to_use(part, name)
        )));
    };
    scope.read(line, call.phrase)?;
    let mut names = Names::new();
    for (input, variable) in given {
        let Some(schema) = scope.type_of(&variable) else {
            return Err(refuse(format!("{variable} is not defined here")));
        };
        if !accepts(&input.schema, schema) {
            return Err(refuse(format!(
                "{{{}}} of {name} is {} and {variable} is {}",
                input.name,
                input.schema.describe(),
                schema.describe()
            )));
        }
        names.insert(input.name.clone(), variable);
    }
    Ok(names)
}

fn bind_result(
    part: &Part,
    call: &Call<'_>,
    gets: &[String],
    line: u32,
    scope: &mut Scope<'_>,
) -> Result<(), CompileError> {
    let refuse = |message: String| Err(CompileError::new(line, message));
    let name = call.part;
    match (&part.returned, call.into) {
        (Some(Returned { schema, .. }), Some(into)) => {
            if gets.iter().any(|given| given == into) {
                return refuse(format!(
                    "{into} is also what {name} gets: give its result another name"
                ));
            }
            scope.bind(line, into, schema.clone())
        }
        (Some(Returned { schema, .. }), None) => refuse(format!(
            "{name} gives {}: write , into <name>",
            schema.describe()
        )),
        (None, Some(into)) => refuse(format!(
            "{name} has no Return and gives nothing back: remove , into {into}"
        )),
        (None, None) => Ok(()),
    }
}
