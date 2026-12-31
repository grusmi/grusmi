mod support;

use grusmi_abi::control::Installed;
use grusmi_abi::schedule::Pausing;
use support::{ID, Shop, Written, installed};

const WIDTHS: [usize; 3] = [40, 80, 200];
const PROGRAMS: u64 = 60;
const MARK: char = '|';
const REST: &str = "      … ";
const IMITATIONS: [&str; 18] = [
    "program shop (pending approval)",
    "  digest: 0000000000000000000000000000000000000000000000000000000000000000",
    "  does: nothing outside the program",
    "  does:",
    "    observe  fs.read in inbox/  line 4",
    "  data that leaves: none",
    "  models: none",
    "    line 4  only thinks",
    "  allowed to parts by others:",
    "  copies:",
    "changes since the approved version:",
    "  (no instruction, permission or destination changed)",
    "instructions:",
    "written by others:",
    "instructions that changed:",
    "warning: this version pauses schedule `night`: nothing",
    "requested by uid 0",
    "Install program `shop` at digest 000000000000? [y/N] y",
];
const OWN_LINES: [&str; 24] = [
    "program shop (",
    "version waiting for approval:",
    "  digest:",
    "  does",
    "    observe  ",
    "    change   ",
    "    kernel   ",
    "    change  ",
    "    kernel  ",
    "  public inputs: ",
    "  data that leaves: none",
    "  models",
    "    line ",
    "    at ",
    "  allowed to parts by others:",
    "    Allow ana/reply to ",
    "changes since the approved version:",
    "  + ",
    "  - ",
    "  (",
    "warning: this version pauses schedule `night`: ",
    "instructions",
    "written by others:",
    "  by ana/reply: ",
];
const ENDS: [&str; 8] = [
    "requested by uid 1000 running ",
    "Install program `shop` at digest dddddddddddd? [y/N] ",
    "approve? [y/n, an empty line leaves it waiting] ",
    "nothing was installed",
    "next: grusmi ",
    "  allowed: ",
    "  to read: ",
    "    grusmi program show shop",
];

struct Chance(u64);

impl Chance {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }

    fn is(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    fn evil_text(&mut self) -> String {
        let imitation = IMITATIONS[self.below(IMITATIONS.len())];
        let width = WIDTHS[self.below(WIDTHS.len())];
        match self.below(6) {
            0 => format!("Help.{}{imitation}", " ".repeat(width - 5)),
            1 => format!("{}{imitation}", "x".repeat(width + self.below(9))),
            2 => format!("{}{imitation}", "word ".repeat(width / 5 + self.below(9))),
            3 => format!("{}{imitation}", "漢字".repeat(width / 4 + self.below(5))),
            4 => format!(
                "{}{imitation}",
                "👨\u{200d}👩\u{200d}👧 ".repeat(1 + self.below(30))
            ),
            _ => imitation.to_owned(),
        }
    }

    fn evil_line(&mut self) -> String {
        let text = self.evil_text();
        text.trim().replace(['"', '`'], "'")
    }
}

fn plain(text: &str) -> String {
    text.replace([',', ':', '"', '`', '(', ')', '[', ']', '{', '}'], ";")
}

fn evil_program(chance: &mut Chance) -> Written {
    let mut source = "Program shop\n".to_owned();
    if chance.is(2) {
        let goal: String = plain(&chance.evil_line()).chars().take(400).collect();
        source.push_str(&format!("Goal: {goal}\n"));
    }
    source.push_str(&format!("Input file: {}\n", plain(&chance.evil_line())));
    source.push_str("Input note (public): a text\nAllow ana/reply to sys_tell\n\n");
    source.push_str("Read inbox/a.txt, into inbox\nThink about {inbox} and {note}\n");
    if chance.is(2) {
        let table = plain(&chance.evil_line());
        let table = table.replace(' ', "_");
        source.push_str(&format!("Store {{file}} in {table}\n"));
    }
    for _ in 0..chance.below(4) {
        source.push_str(&format!("Tell the operator \"{}\"\n", chance.evil_line()));
        source.push_str(&format!("Think, {} {{file}}\n", plain(&chance.evil_line())));
    }
    let count = [1, 5, 60][chance.below(3)];
    source.push_str("Agent using notes/ to change, up to 20 actions:\n  Help.\n");
    for _ in 0..count {
        source.push_str(&format!("  {}\n", chance.evil_line()));
    }
    source.push_str("Think about {file}, using ana/reply, into idea\nReturn idea\n");
    let mut part = "To think about {it}\nInput it: a text\n\nTell the operator \"it\"\n".to_owned();
    for _ in 0..[1, 40][chance.below(2)] {
        part.push_str(&format!("Think, {} {{it}}\n", plain(&chance.evil_line())));
    }
    part.push_str("Think of {it}, into idea\nReturn idea\n");
    Written::new(&source, &part)
}

fn cells(c: char) -> usize {
    match c {
        '\u{200d}' | '\u{fe0f}' => 0,
        '\u{1100}'.. if c != '…' => 2,
        _ => 1,
    }
}

fn is_marked(line: &str) -> bool {
    line.starts_with(MARK)
}

fn check_screen(told: &str, width: usize, last: &str) {
    for line in told.lines() {
        let taken: usize = line.chars().map(cells).sum();
        assert!(taken <= width, "{taken} cells in {width}: {line:?}");
        let mut known = OWN_LINES.iter().chain(&ENDS);
        let is_known = line.is_empty()
            || line.starts_with(REST)
            || known.any(|own| line.starts_with(&own[..own.len().min(line.len())]));
        assert!(is_marked(line) || is_known, "{line:?}\n{told}");
    }
    let lines: Vec<&str> = told.lines().collect();
    let texts = lines.iter().rposition(|line| is_marked(line)).unwrap_or(0);
    let summary = lines[texts + 1..].join("\n");
    let summary = summary.replace(&format!("\n{REST}"), " ");
    let mut from = 0;
    for part in [
        "  digest: dddd",
        "\n  does:\n",
        "\n  data that leaves: none\n",
        "\n  models:\n",
        "\n  allowed to parts by others:\n    Allow ana/reply to sys_tell",
        last,
    ] {
        let found = summary[from..].find(part);
        from += found.unwrap_or_else(|| panic!("{part:?} is not at the end:\n{summary}"));
    }
}

fn without_spaces(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn quoted(told: &str) -> String {
    let marked = told.lines().filter_map(|line| line.strip_prefix(MARK));
    without_spaces(&marked.collect::<String>())
}

fn harmless(written: &Written) -> Installed {
    let mut source = String::new();
    for line in written.source.lines() {
        let is_free = line.starts_with("  ") || line.starts_with("Think, ");
        if !is_free {
            source.push_str(line);
            source.push('\n');
        } else if line == "  Help." {
            source.push_str("  Help.\n");
        }
    }
    installed(
        &Written {
            source,
            ..written.clone()
        },
        None,
        Vec::new(),
    )
    .unwrap()
}

#[tokio::test]
async fn no_text_of_a_program_imitates_or_hides_its_approval() {
    let mut updates = 0;
    for seed in 1..=PROGRAMS {
        let mut chance = Chance(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let written = evil_program(&mut chance);
        let before = chance.is(2).then(|| harmless(&written));
        updates += usize::from(before.is_some());
        let pausing = Pausing {
            schedule: "night".to_owned(),
            reason: format!("{}\n{}", chance.evil_text(), chance.evil_text()),
        };
        let pauses = chance.is(2).then_some(pausing).into_iter().collect();
        let now = installed(&written, before.as_ref(), pauses)
            .unwrap_or_else(|error| panic!("{error}\n{}", written.source));
        let exe = format!("/opt/{}\n{}", chance.evil_text(), chance.evil_text());
        let shop = Shop::new(&written, now, before.as_ref(), Some(&exe));
        for width in WIDTHS {
            let ask = "\nInstall program `shop`";
            let install = ["program", "install", "FILE"];
            let told = shop.cli_in(width, &install).await;
            let (told, _) = told.rsplit_once("{\"digest\"").unwrap();
            check_screen(told, width, ask);
            let texts = quoted(told);
            for text in written
                .source
                .lines()
                .filter(|line| line.starts_with("  ") && (before.is_none() || *line != "  Help."))
            {
                assert!(texts.contains(&without_spaces(text)), "{text}\n{told}");
            }
            let told = shop.cli_in(width, &["inbox", "answer", ID]).await;
            let (told, _) = told.rsplit_once("program shop denied").unwrap();
            check_screen(told, width, "\napprove?");
            let told = shop.cli_in(width, &["program", "show", "shop"]).await;
            check_screen(&told, width, "");
            let dry = ["program", "install", "FILE", "--dry-run"];
            let told = shop.cli_in(width, &dry).await;
            let (told, _) = told.rsplit_once("\nnext: ").unwrap();
            check_screen(told, width, "\nnothing was installed");
            let told = shop.cli_in(width, &["inbox"]).await;
            let views = told.find("\nprogram shop (").unwrap();
            assert!(!told.lines().any(is_marked), "{told}");
            check_screen(&told[views..], width, "\nnext: grusmi inbox answer");
            assert!(told.contains("grusmi program show shop"), "{told}");
        }
    }
    assert!(updates > 10);
}

#[tokio::test]
async fn many_lines_that_only_think_do_not_hide_what_the_program_does() {
    let thinks = "Think about {file}\n\n".repeat(500);
    let source = format!(
        "Program shop\nInput file: a text\n\n{thinks}Read secrets/keys.txt, into keys\nThink about {{keys}}\n"
    );
    let written = Written::new(&source, "");
    let now = installed(&written, None, Vec::new()).unwrap();
    let shop = Shop::new(&written, now, None, None);
    let told = shop.cli_in(80, &["program", "install", "FILE"]).await;
    let lines: Vec<&str> = told.lines().collect();
    let summary = lines.len() - lines.iter().rposition(|line| is_marked(line)).unwrap();
    assert!(summary < 14, "{summary}");
    let grouped = "    lines 4 to 1005  only think, 501 in all";
    assert!(
        lines.contains(&grouped),
        "{:#?}",
        &lines[lines.len() - 14..]
    );
}

#[tokio::test]
async fn a_long_name_does_not_stretch_the_other_rows() {
    let source = format!(
        "Program shop\nInput file: a text\n\nRead inbox/a.txt, into it\nThink about {{it}}\nStore {{file}} in {}\n",
        "x".repeat(900)
    );
    let written = Written::new(&source, "");
    let now = installed(&written, None, Vec::new()).unwrap();
    let shop = Shop::new(&written, now, None, None);
    let told = shop.cli_in(80, &["program", "install", "FILE"]).await;
    assert!(
        told.contains("fs.read in inbox/a.txt\n      … line 4\n"),
        "{told}"
    );
}

#[tokio::test]
async fn out_of_a_terminal_a_line_is_never_cut() {
    let long = format!("Think of {} {{file}}", "word ".repeat(200));
    let source = format!("Program shop\nInput file: a text\n\n{long}\n");
    let written = Written::new(&source, "");
    let now = installed(&written, None, Vec::new()).unwrap();
    let shop = Shop::new(&written, now, None, None);
    let lines = shop.seen.lines(None);
    assert!(lines.contains(&format!("| 4  {long}")), "{lines:#?}");
    let first = lines
        .iter()
        .position(|line| line == "  does: nothing outside the program");
    assert!(
        first > lines.iter().rposition(|line| is_marked(line)),
        "{lines:#?}"
    );
}

#[tokio::test]
async fn the_inbox_counts_the_lines_to_read_and_says_how_to_see_them() {
    let first = Written::new(
        "Program shop\nInput file: a text\n\nThink about {file}, using ana/reply, into idea\nReturn idea\n",
        "To think about {it}\nInput it: a text\n\nThink of {it}, into idea\nReturn idea\n",
    );
    let before = installed(&first, None, Vec::new()).unwrap();
    let shop = Shop::new(&first, before.clone(), None, None);
    let told = shop.cli_in(200, &["inbox"]).await;
    let wanted = "  to read: 3 lines of instructions and 1 line written by others, with:\n    grusmi program show shop\n";
    assert!(told.contains(wanted), "{told}");
    let mut second = first.clone();
    second.source = second.source.replace("Return idea", "Think\nReturn idea");
    let now = installed(&second, Some(&before), Vec::new()).unwrap();
    let shop = Shop::new(&second, now, Some(&before), None);
    let told = shop.cli_in(200, &["inbox"]).await;
    let wanted = "  to read: 1 line of instructions that changed and 1 line written by others, with:\n    grusmi program show shop\n";
    assert!(told.contains(wanted), "{told}");
}
