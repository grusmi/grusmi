use crate::CompileError;

pub(crate) const INDENT_WIDTH: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) number: u32,
    pub(crate) depth: usize,
    pub(crate) text: String,
}

fn continues(previous: &Line, depth: usize) -> bool {
    previous.text.ends_with(',') && depth > previous.depth
}

pub(crate) fn count_lines(source: &str) -> u32 {
    u32::try_from(source.lines().count()).unwrap_or(u32::MAX)
}

pub(crate) fn read_lines(source: &str) -> Result<Vec<Line>, CompileError> {
    let mut lines: Vec<Line> = Vec::new();
    for (index, raw) in source.lines().enumerate() {
        let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if raw.trim().is_empty() {
            continue;
        }
        let leading = raw.len() - raw.trim_start().len();
        let indentation = &raw[..leading];
        if indentation.contains('\t') {
            return Err(CompileError::new(
                number,
                "tabs are not allowed in indentation",
            ));
        }
        if leading % INDENT_WIDTH != 0 {
            return Err(CompileError::new(
                number,
                "indentation must be a multiple of two spaces",
            ));
        }
        let depth = leading / INDENT_WIDTH;
        let text = raw[leading..].trim_end();
        if let Some(previous) = lines.last_mut()
            && continues(previous, depth)
        {
            previous.text.push(' ');
            previous.text.push_str(text);
            continue;
        }
        lines.push(Line {
            number,
            depth,
            text: text.to_owned(),
        });
    }
    Ok(lines)
}
