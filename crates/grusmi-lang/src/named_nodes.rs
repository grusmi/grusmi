use crate::CompileError;
use crate::actions::shown_phrases;
use crate::body::Scope;
use crate::calls::node_named;
use crate::lines::Line;

const TO_A_MODEL: &str = "To ask a model instead, do not name a node after , using.";

pub(crate) fn check_names_no_node(line: &Line, scope: &Scope<'_>) -> Result<(), CompileError> {
    let Some(node) = node_named(&line.text, scope) else {
        return Ok(());
    };
    let offered = scope.phrases().of_node(node);
    let message = if offered.is_empty() {
        format!(
            "{node} is a node and offers no action now, so this line cannot use it. {TO_A_MODEL}"
        )
    } else {
        format!(
            "{node} is a node and this line is none of its actions: write it as {}. {TO_A_MODEL}",
            shown_phrases(&offered)
        )
    };
    Err(CompileError::new(line.number, message))
}
