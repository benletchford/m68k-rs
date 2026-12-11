//! Reader for `tests/fixtures/timing/*.txt`: the timing tables of
//! Motorola's user's manuals, in the manuals' form. One line has the clocks
//! by addressing mode, the lines behind it the instructions which have them.

use std::collections::{BTreeMap, HashMap};

/// One instruction with one addressing mode.
pub struct Form {
    /// Table or section of the manual.
    pub table: &'static str,
    pub page: &'static str,
    /// What the machine needs to run it, or "-".
    pub setup: &'static str,
    /// The assembly, where `<ea>` stands for the addressing mode.
    pub assembly: &'static str,
    pub mode: &'static str,
    pub code: Vec<u16>,
    /// The file's header says what they are.
    pub clocks: Vec<i32>,
}

impl std::fmt::Display for Form {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (table, page, assembly, mode) = (self.table, self.page, self.assembly, self.mode);
        let setup = self.setup;
        write!(
            f,
            "table {table} page {page} setup {setup}: {assembly} with {mode}"
        )
    }
}

fn words(hex: &str) -> Vec<u16> {
    assert!(hex.len().is_multiple_of(4), "not in words: {hex}");
    (0..hex.len())
        .step_by(4)
        .map(|i| u16::from_str_radix(&hex[i..i + 4], 16).unwrap())
        .collect()
}

/// An instruction's code: the operation word without its `<ea>` field and
/// the words before the ones of the `<ea>`, and those behind (after a "+").
fn assemble(code: &str, mode: u16, extension: &[u16]) -> Vec<u16> {
    let (before, behind) = code.split_once('+').unwrap_or((code, ""));
    let mut code = words(before);
    code[0] |= mode;
    code.extend(extension);
    code.extend(words(behind));
    code
}

pub fn forms(text: &'static str) -> Vec<Form> {
    let mut modes: HashMap<&str, (u16, Vec<u16>)> = HashMap::new();
    let mut heading = ("", "", "-");
    let mut clocks: Vec<&str> = Vec::new();
    let mut forms = Vec::new();
    let lines = text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    for line in lines {
        if let Some(mode) = line.strip_prefix("ea ") {
            let (name, code) = mode.split_once("  ").unwrap();
            let (field, extension) = code.split_once(' ').unwrap_or((code, ""));
            let field = u16::from_str_radix(field, 16).unwrap();
            modes.insert(name, (field, words(extension)));
        } else if let Some(table) = line.strip_prefix("= ") {
            let mut parts = table.split("  ");
            let name = parts.next().unwrap();
            let page = parts.next().unwrap().strip_prefix("p. ").unwrap();
            heading = (name, page, parts.next().unwrap_or("-"));
        } else if let Some(first) = line.strip_prefix("* ") {
            clocks = first.split_whitespace().collect();
        } else if let Some(instructions) = line.strip_prefix("    ") {
            for instruction in instructions.trim_end_matches('|').split(" | ") {
                let (assembly, code) = instruction.trim().rsplit_once(' ').unwrap();
                for entry in clocks.chunks(2) {
                    let (mode, values) = (entry[0], entry[1]);
                    let code = if mode == "-" {
                        words(code)
                    } else {
                        let (field, extension) = &modes[mode];
                        assemble(code, *field, extension)
                    };
                    forms.push(Form {
                        table: heading.0,
                        page: heading.1,
                        setup: heading.2,
                        assembly,
                        mode,
                        code,
                        clocks: values.split('/').map(|v| v.parse().unwrap()).collect(),
                    });
                }
            }
        } else {
            clocks.extend(line.split_whitespace());
        }
    }
    forms
}

/// Collects what differs; `TIMING_REPORT=1` with `--nocapture` lists it.
#[derive(Default)]
pub struct Report {
    tables: BTreeMap<&'static str, (usize, usize)>,
    differ: Vec<String>,
}

impl Report {
    pub fn add(&mut self, form: &Form, manual: i32, core: Result<i32, String>) {
        let counts = self.tables.entry(form.table).or_default();
        counts.0 += 1;
        if core != Ok(manual) {
            counts.1 += 1;
            self.differ
                .push(format!("{form}: manual {manual}, core {core:?}"));
        }
    }

    pub fn finish(self, what: &str, forms: usize) {
        if std::env::var_os("TIMING_REPORT").is_some() {
            for (table, (rows, differ)) in &self.tables {
                println!("{what}: table={table} rows={rows} differ={differ}");
            }
            for text in &self.differ {
                println!("DIFF {what}: {text}");
            }
        }
        let rows: usize = self.tables.values().map(|t| t.0).sum();
        let differ = self.differ.len();
        println!("{what}: rows={rows} differ={differ}");
        // A table that is not read would pass.
        assert_eq!(rows, forms, "{what}: rows");
        assert!(
            differ == 0,
            "{what}: {differ} of {rows} differ, first: {}",
            self.differ[0]
        );
    }
}
