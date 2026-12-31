use std::collections::{BTreeMap, BTreeSet};

use grusmi_abi::copies::{COPY_NAME, copy_scope};
use grusmi_abi::exe::{Capability, Piece, Reference, reference_spans};
use grusmi_abi::{Collect, Loop, Over, Schema, Step, Value};

pub(crate) type Names = BTreeMap<String, String>;

pub(crate) struct Linking<'n> {
    pub(crate) names: &'n Names,
    pub(crate) after: u32,
}

pub(crate) fn fresh(name: &str, taken: &BTreeSet<String>) -> String {
    let mut candidate = name.to_owned();
    let mut number = 2;
    while taken.contains(&candidate) {
        candidate = format!("{name}_{number}");
        number += 1;
    }
    candidate
}

impl Linking<'_> {
    pub(crate) fn steps(&self, body: &[Step]) -> Vec<Step> {
        body.iter().map(|step| self.step(step)).collect()
    }

    fn line(&self, line: u32) -> u32 {
        self.after + line
    }

    fn name(&self, name: &str) -> String {
        self.names
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_owned())
    }

    fn into(&self, into: Option<&String>) -> Option<String> {
        into.map(|name| self.name(name))
    }

    fn reads(&self, reads: &[String]) -> Vec<String> {
        let mut renamed: Vec<String> = Vec::new();
        for name in reads.iter().map(|name| self.name(name)) {
            if !renamed.contains(&name) {
                renamed.push(name);
            }
        }
        renamed
    }

    fn text(&self, text: &str) -> String {
        let mut renamed = String::with_capacity(text.len());
        let mut copied = 0;
        for (name, span) in reference_spans(text) {
            renamed.push_str(&text[copied..span.start]);
            renamed.push_str(&format!("{{{}}}", self.name(name)));
            copied = span.end;
        }
        renamed.push_str(&text[copied..]);
        renamed
    }

    fn can(&self, can: &[Capability]) -> Vec<Capability> {
        let mut renamed: Vec<Capability> = can
            .iter()
            .map(|held| match held.copy() {
                Some(copy) => Capability {
                    op: held.op.clone(),
                    scope: Some(copy_scope(&self.name(copy))),
                },
                None => held.clone(),
            })
            .collect();
        renamed.sort();
        renamed
    }

    fn arguments(
        &self,
        arguments: &BTreeMap<String, Vec<Piece>>,
        schema: &Schema,
    ) -> BTreeMap<String, Vec<Piece>> {
        let names_a_copy = |hole: &str| hole == COPY_NAME && *schema == Schema::Resource;
        arguments
            .iter()
            .map(|(hole, pieces)| {
                let pieces = pieces.iter().map(|piece| match piece {
                    Piece::Var(name) => Piece::Var(self.name(name)),
                    Piece::Text(text) if names_a_copy(hole) => Piece::Text(self.name(text)),
                    Piece::Text(text) => Piece::Text(text.clone()),
                });
                (hole.clone(), pieces.collect())
            })
            .collect()
    }

    fn reference(&self, reference: &Reference) -> Reference {
        Reference {
            var: self.name(&reference.var),
            field: reference.field.clone(),
        }
    }

    fn repeated(&self, repeated: &Loop) -> Loop {
        Loop {
            line: self.line(repeated.line),
            each: self.name(&repeated.each),
            over: match &repeated.over {
                Over::Items(name) => Over::Items(self.name(name)),
                Over::Parts(name) => Over::Parts(self.name(name)),
            },
            schema: repeated.schema.clone(),
            at_once: repeated.at_once,
            messages: repeated.messages,
            collect: repeated.collect.as_ref().map(|collect| Collect {
                var: self.name(&collect.var),
                into: self.name(&collect.into),
                schema: collect.schema.clone(),
            }),
            body: self.steps(&repeated.body),
        }
    }

    fn step(&self, step: &Step) -> Step {
        match step {
            Step::Instruct {
                line,
                text,
                schema,
                into,
                can,
                reads,
            } => Step::Instruct {
                line: self.line(*line),
                text: self.text(text),
                schema: schema.clone(),
                into: self.into(into.as_ref()),
                can: self.can(can),
                reads: self.reads(reads),
            },
            Step::Act {
                line,
                text,
                op,
                arguments,
                can,
                reads,
                schema,
                into,
            } => Step::Act {
                line: self.line(*line),
                text: self.text(text),
                op: op.clone(),
                arguments: self.arguments(arguments, schema),
                can: self.can(can),
                reads: self.reads(reads),
                schema: schema.clone(),
                into: self.into(into.as_ref()),
            },
            Step::Agent {
                line,
                objective,
                can,
                limits,
                reads,
                schema,
                into,
            } => Step::Agent {
                line: self.line(*line),
                objective: self.text(objective),
                can: self.can(can),
                limits: *limits,
                reads: self.reads(reads),
                schema: schema.clone(),
                into: self.into(into.as_ref()),
            },
            Step::Decide {
                line,
                question,
                options,
                into,
                reads,
            } => Step::Decide {
                line: self.line(*line),
                question: self.text(question),
                options: options.clone(),
                into: self.name(into),
                reads: self.reads(reads),
            },
            Step::If {
                line,
                condition,
                then,
                otherwise,
            } => Step::If {
                line: self.line(*line),
                condition: grusmi_abi::exe::Condition {
                    of: self.reference(&condition.of),
                    test: condition.test.clone(),
                },
                then: self.steps(then),
                otherwise: self.steps(otherwise),
            },
            Step::Parallel { line, branches } => Step::Parallel {
                line: self.line(*line),
                branches: self.steps(branches),
            },
            Step::ForEach(repeated) => Step::ForEach(self.repeated(repeated)),
            Step::Return { line, value } => Step::Return {
                line: self.line(*line),
                value: match value {
                    Value::Var(reference) => Value::Var(self.reference(reference)),
                    Value::Text(text) => Value::Text(text.clone()),
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grusmi_abi::exe::Limits;

    fn names(pairs: &[(&str, &str)]) -> Names {
        let pairs = pairs.iter();
        pairs
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect()
    }

    fn instruct(line: u32, text: &str, into: &str, reads: &[&str]) -> Step {
        Step::Instruct {
            line,
            text: text.to_owned(),
            schema: Schema::Text,
            into: Some(into.to_owned()),
            can: Vec::new(),
            reads: reads.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn names_change_places_all_at_once() {
        let names = names(&[("a", "b"), ("b", "a")]);
        let linking = Linking {
            names: &names,
            after: 10,
        };
        assert_eq!(
            linking.steps(&[instruct(
                3,
                "Join {a}, {b}, {c} and {A}",
                "a",
                &["a", "b", "c"]
            )]),
            [instruct(
                13,
                "Join {b}, {a}, {c} and {A}",
                "b",
                &["b", "a", "c"]
            )]
        );
    }

    #[test]
    fn two_names_that_become_one_are_read_once() {
        let names = names(&[("a", "x"), ("b", "x")]);
        let linking = Linking {
            names: &names,
            after: 0,
        };
        assert_eq!(
            linking.steps(&[instruct(1, "Join {a} and {b}", "c", &["a", "b"])]),
            [instruct(1, "Join {x} and {x}", "c", &["x"])]
        );
    }

    #[test]
    fn a_copy_takes_its_new_name_to_what_uses_it() {
        let can = |place: &str| -> Vec<Capability> {
            let op = |name: &str| format!("copy.{name} in {place}").parse().unwrap();
            vec![op("read"), op("write"), "fs.read in work/".parse().unwrap()]
        };
        let agent = |line, copy: &str| Step::Agent {
            line,
            objective: "Improve it".to_owned(),
            can: can(copy),
            limits: Limits::default(),
            reads: Vec::new(),
            schema: Schema::Text,
            into: None,
        };
        let copying = |line, copy: &str| Step::Act {
            line,
            text: "Copy src/".to_owned(),
            op: "fs.copy".to_owned(),
            arguments: [
                ("path".to_owned(), vec![Piece::Text("work".to_owned())]),
                (COPY_NAME.to_owned(), vec![Piece::Text(copy.to_owned())]),
            ]
            .into(),
            can: vec!["fs.copy in work/".parse().unwrap()],
            reads: Vec::new(),
            schema: Schema::Resource,
            into: Some(copy.to_owned()),
        };
        let names = names(&[("work", "work_2")]);
        let linking = Linking {
            names: &names,
            after: 5,
        };
        assert_eq!(
            linking.steps(&[copying(1, "work"), agent(2, "work/")]),
            [copying(6, "work_2"), agent(7, "work_2/")]
        );
    }

    #[test]
    fn a_fresh_name_is_the_first_one_that_is_free() {
        let taken = ["draft", "draft_2"].map(str::to_owned).into();
        assert_eq!(fresh("draft", &taken), "draft_3");
        assert_eq!(fresh("answer", &taken), "answer");
    }
}
