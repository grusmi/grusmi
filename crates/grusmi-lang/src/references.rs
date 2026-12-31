use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::CompileError;

#[derive(Debug, Default)]
struct Book {
    declared: BTreeMap<String, u32>,
    used: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Uses {
    book: Rc<RefCell<Book>>,
}

impl Uses {
    pub(crate) fn declare(&self, name: &str, line: u32) {
        self.book
            .borrow_mut()
            .declared
            .entry(name.to_owned())
            .or_insert(line);
    }

    pub(crate) fn mark(&self, name: &str) {
        self.book.borrow_mut().used.insert(name.to_owned());
    }

    pub(crate) fn names(&self) -> BTreeSet<String> {
        self.book.borrow().declared.keys().cloned().collect()
    }

    pub(crate) fn check(&self) -> Result<(), CompileError> {
        let book = self.book.borrow();
        let unused = book
            .declared
            .iter()
            .filter(|(name, _)| !book.used.contains(*name))
            .min_by_key(|(_, line)| **line);
        match unused {
            Some((name, line)) => Err(CompileError::new(
                *line,
                format!(
                    "{name} is never used; to use it in an instruction write {{{name}}} between braces"
                ),
            )),
            None => Ok(()),
        }
    }
}
