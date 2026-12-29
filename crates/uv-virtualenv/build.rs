use std::env;
use std::io::{self, Write};
use std::path::PathBuf;

use fs_err as fs;
use regex::regex;

const SCRIPTS: &[&str] = &[
    "activate",
    "activate.csh",
    "activate.fish",
    "activate.nu",
    "activate.xsh",
    "activate.ps1",
    "activate.bat",
    "deactivate.bat",
    "pydoc.bat",
    "activate_this.py",
];

fn main() -> io::Result<()> {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    // Only the replacement values depend on the environment. Store the match offsets with each
    // embedded script so creating a virtual environment never needs to scan the script for keys.
    let mut output = fs::File::create(out_dir.join("activators.rs"))?;
    writeln!(output, "&[")?;
    for name in SCRIPTS {
        let path = format!("src/activator/{name}");
        println!("cargo::rerun-if-changed={path}");
        let source = fs::read_to_string(path)?;
        let placeholders = regex!(r"\{\{ [A-Z0-9_]+ \}\}")
            .find_iter(&source)
            .map(|capture| (capture.start(), capture.end()))
            .collect::<Vec<_>>();
        writeln!(
            output,
            "({name:?}, ActivationTemplate {{ source: {source:?}, placeholders: &{placeholders:?} }}),"
        )?;
    }
    writeln!(output, "]")
}
