use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Addon {
    pub name: String,
    pub depends_on: Vec<String>,
}

pub fn get_root_dir(path: &Path) -> PathBuf {
    match path.parent() {
        None => path.to_owned(),
        Some(parent) => match parent.to_str().unwrap() {
            "" => path.to_owned(),
            &_ => get_root_dir(parent),
        },
    }
}
