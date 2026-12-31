use std::io::{self, Write};
use std::os::fd::AsFd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: usize,
    pub height: usize,
}

impl Default for Size {
    fn default() -> Size {
        Size {
            width: 80,
            height: 24,
        }
    }
}

pub fn size_of(stream: impl AsFd) -> Size {
    let fallback = Size::default();
    let known = |cells: u16, otherwise: usize| match usize::from(cells) {
        0 => otherwise,
        cells => cells,
    };
    rustix::termios::tcgetwinsize(stream).map_or(fallback, |size| Size {
        width: known(size.ws_col, fallback.width),
        height: known(size.ws_row, fallback.height),
    })
}

pub fn fitted(mut lines: Vec<String>, height: usize) -> Vec<String> {
    let room = height.saturating_sub(1).max(1);
    if lines.len() <= room {
        return lines;
    }
    if room < 3 {
        lines.truncate(room);
        return lines;
    }
    let tail = lines.split_off(lines.len() - (room - 2));
    let hidden = lines.len() - 1;
    lines.truncate(1);
    lines.push(format!("  … {hidden} more lines"));
    lines.extend(tail);
    lines
}

pub struct Redraw<W: Write> {
    out: W,
    drawn: usize,
}

impl<W: Write> Redraw<W> {
    pub fn new(out: W) -> Redraw<W> {
        Redraw { out, drawn: 0 }
    }

    pub fn out(&mut self) -> &mut W {
        &mut self.out
    }

    pub fn written(&self) -> usize {
        self.drawn
    }

    pub fn draw(&mut self, lines: &[String]) -> io::Result<()> {
        if self.drawn > 0 {
            write!(self.out, "\x1b[{}F\x1b[J", self.drawn)?;
        }
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        self.drawn = lines.len();
        self.out.flush()
    }

    pub fn keep(&mut self) -> io::Result<()> {
        self.drawn = 0;
        self.out.flush()
    }
}
