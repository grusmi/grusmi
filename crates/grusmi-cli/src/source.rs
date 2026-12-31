use std::path::Path;

pub(crate) const EXTENSIONS: [&str; 2] = ["grus", "g"];

pub(crate) fn is_source(path: &Path) -> bool {
    path.extension()
        .is_some_and(|found| EXTENSIONS.iter().any(|known| found == *known))
}

pub(crate) fn names_a_file(program: &str) -> bool {
    program.contains('/') || is_source(Path::new(program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_or_a_known_extension_names_a_file() {
        for file in ["notes.grus", "notes.g", "./notes", "dir/notes.txt"] {
            assert!(names_a_file(file), "{file}");
        }
        for installed in ["notes", "notes.txt", "g", "grus", ".g"] {
            assert!(!names_a_file(installed), "{installed}");
        }
    }
}
