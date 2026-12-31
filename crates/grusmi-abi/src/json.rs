use std::mem;

use serde_json::{Map, Value};

use crate::number::parse_number;

const MAX_DEPTH: usize = 100;

pub(crate) struct Parsed {
    pub(crate) value: Value,
    pub(crate) repeated: bool,
}

pub(crate) fn parse(text: &str) -> Option<Parsed> {
    let text = text.trim_matches(is_blank);
    let mut reader = Reader::new(text);
    let mut parsed = reader.value().ok()?;
    while parsed.is_none() {
        parsed = reader.step().ok()?;
    }
    parsed.filter(|_| reader.at == text.len())
}

pub(crate) fn containers(text: &str) -> Vec<&str> {
    let mut reader = Reader::new(text);
    while let Some(start) = reader.next_opening() {
        reader.at = start;
        let mut outcome = reader.value();
        while matches!(outcome, Ok(None)) {
            outcome = reader.step();
        }
        if let Err(Resume(at)) = outcome {
            reader.stack.clear();
            reader.at = at;
        }
    }
    reader.closed.into_iter().map(|span| &text[span]).collect()
}

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.')
}

struct Resume(usize);

type Step = Result<Option<Parsed>, Resume>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    FirstItem,
    Item,
    FirstKey,
    Key,
    Colon,
    Separator,
}

enum Container {
    List(Vec<Value>),
    Object(Map<String, Value>, String),
}

struct Open {
    start: usize,
    closed_before: usize,
    container: Container,
    expect: Expect,
    repeated: bool,
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    last_string: Option<usize>,
    stack: Vec<Open>,
    closed: Vec<std::ops::Range<usize>>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Reader<'a> {
        Reader {
            text,
            at: 0,
            last_string: None,
            stack: Vec::new(),
            closed: Vec::new(),
        }
    }

    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn next_opening(&self) -> Option<usize> {
        self.text[self.at..]
            .find(['{', '['])
            .map(|offset| self.at + offset)
    }

    fn fail<T>(&self) -> Result<T, Resume> {
        Err(Resume(self.last_string.unwrap_or(self.at)))
    }

    fn step(&mut self) -> Step {
        while self.byte().is_some_and(|byte| is_blank(char::from(byte))) {
            self.at += 1;
        }
        let Some(expect) = self.stack.last().map(|open| open.expect) else {
            return self.fail();
        };
        match (expect, self.byte()) {
            (Expect::FirstItem | Expect::Separator, Some(b']')) => self.close(b']'),
            (Expect::FirstKey | Expect::Separator, Some(b'}')) => self.close(b'}'),
            (Expect::FirstItem | Expect::Item, Some(_)) => {
                let read = self.value()?;
                self.place(read)
            }
            (Expect::FirstKey | Expect::Key, Some(b'"')) => {
                let key = self.string()?;
                self.name(key)
            }
            (Expect::Colon, Some(b':')) => self.advance(Expect::Item),
            (Expect::Separator, Some(b',')) => {
                let object = self
                    .stack
                    .last()
                    .is_some_and(|open| matches!(open.container, Container::Object(..)));
                self.advance(if object { Expect::Key } else { Expect::Item })
            }
            _ => self.fail(),
        }
    }

    fn advance(&mut self, expect: Expect) -> Step {
        self.at += 1;
        self.last_string = None;
        self.expect(expect);
        Ok(None)
    }

    fn expect(&mut self, expect: Expect) {
        if let Some(open) = self.stack.last_mut() {
            open.expect = expect;
        }
    }

    fn name(&mut self, key: String) -> Step {
        if let Some(open) = self.stack.last_mut()
            && let Container::Object(fields, name) = &mut open.container
        {
            open.repeated |= fields.contains_key(&key);
            *name = key;
        }
        self.expect(Expect::Colon);
        Ok(None)
    }

    fn place(&mut self, read: Option<Parsed>) -> Step {
        let Some(read) = read else {
            return Ok(None);
        };
        let Some(open) = self.stack.last_mut() else {
            return Ok(Some(read));
        };
        open.repeated |= read.repeated;
        open.expect = Expect::Separator;
        match &mut open.container {
            Container::List(items) => items.push(read.value),
            Container::Object(fields, name) => {
                fields.insert(mem::take(name), read.value);
            }
        }
        Ok(None)
    }

    fn open(&mut self, container: Container, expect: Expect) -> Step {
        if self.stack.len() >= MAX_DEPTH {
            return self.fail();
        }
        self.stack.push(Open {
            start: self.at,
            closed_before: self.closed.len(),
            container,
            expect,
            repeated: false,
        });
        self.at += 1;
        Ok(None)
    }

    fn close(&mut self, bracket: u8) -> Step {
        let matches = self
            .stack
            .last()
            .is_some_and(|open| matches!(open.container, Container::List(_)) == (bracket == b']'));
        if !matches {
            return self.fail();
        }
        let Some(open) = self.stack.pop() else {
            return self.fail();
        };
        self.at += 1;
        self.last_string = None;
        self.closed.truncate(open.closed_before);
        self.closed.push(open.start..self.at);
        let value = match open.container {
            Container::List(items) => Value::Array(items),
            Container::Object(fields, _) => Value::Object(fields),
        };
        self.place(Some(Parsed {
            value,
            repeated: open.repeated,
        }))
    }

    fn value(&mut self) -> Step {
        self.last_string = None;
        let value = match self.byte() {
            Some(b'[') => return self.open(Container::List(Vec::new()), Expect::FirstItem),
            Some(b'{') => {
                let object = Container::Object(Map::new(), String::new());
                return self.open(object, Expect::FirstKey);
            }
            Some(b'"') => Value::from(self.string()?),
            _ => self.word()?,
        };
        Ok(Some(Parsed {
            value,
            repeated: false,
        }))
    }

    fn word(&mut self) -> Result<Value, Resume> {
        let rest = &self.text[self.at..];
        let end = rest
            .bytes()
            .position(|byte| !is_word(byte))
            .unwrap_or(rest.len());
        let value = match &rest[..end] {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "null" => Value::Null,
            word => match parse_number(word) {
                Some(number) => Value::Number(number),
                None => return self.fail(),
            },
        };
        self.at += end;
        Ok(value)
    }

    fn string(&mut self) -> Result<String, Resume> {
        let start = self.at;
        self.last_string = Some(start + 1);
        let mut escaped = false;
        let length = self.text.as_bytes()[start + 1..].iter().position(|byte| {
            if escaped {
                escaped = false;
                return *byte < b' ';
            }
            escaped = *byte == b'\\';
            *byte == b'"' || *byte < b' '
        });
        let Some(length) = length else {
            return self.fail();
        };
        let end = start + 1 + length + 1;
        match serde_json::from_str(&self.text[start..end]) {
            Ok(text) => {
                self.at = end;
                Ok(text)
            }
            Err(_) => self.fail(),
        }
    }
}
