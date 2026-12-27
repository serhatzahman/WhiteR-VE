//! Lists everything in `assets`, so that `whiterd` contains the whole web interface.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=assets");
    let missing = || io::Error::other("this has to be run by cargo");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or_else(missing)?).join("assets");
    let mut files = Vec::new();
    collect(&root, &mut files)?;
    let mut names = files
        .iter()
        .filter_map(|path| path.strip_prefix(&root).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>();
    names.sort();
    let mut list = "static FILES: &[(&str, &[u8])] = &[\n".to_owned();
    for name in names {
        let path = format!("/assets/{name}");
        writeln!(
            list,
            "    ({name:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), {path:?}))),"
        )
        .map_err(io::Error::other)?;
    }
    list.push_str("];\n");
    let target = env::var_os("OUT_DIR").ok_or_else(missing)?;
    fs::write(PathBuf::from(target).join("files.rs"), list)
}
