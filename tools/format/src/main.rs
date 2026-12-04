mod spacing;

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const FORMAT_MANIFEST: &str = "tools/format/Cargo.toml";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo format: {error}");

            ExitCode::FAILURE
        }
    }
}

fn run() -> io::Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();

    let check = match args.as_slice() {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err(io::Error::other("usage: cargo format [--check]")),
    };

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    rustfmt(&root, "Cargo.toml", check)?;
    rustfmt(&root, FORMAT_MANIFEST, check)?;

    let mut files = Vec::new();

    for directory in ["src", "tests", "examples", "benches", "tools/format/src"] {
        let path = root.join(directory);

        if path.is_dir() {
            collect_rust_files(&path, &mut files)?;
        }
    }

    let build_script = root.join("build.rs");

    if build_script.is_file() {
        files.push(build_script);
    }

    files.sort();

    let mut found_missing = false;

    for path in files {
        let source = fs::read_to_string(&path)?;
        let relative = path.strip_prefix(&root).unwrap_or(&path);

        let missing = spacing::missing_blank_lines(&source)
            .map_err(|error| io::Error::other(format!("{}: {error}", relative.display())))?;

        if missing.is_empty() {
            continue;
        }

        if check {
            for line in missing {
                eprintln!(
                    "{}:{line}: insert a blank line before this step",
                    relative.display()
                );
            }

            found_missing = true;
        } else {
            fs::write(path, spacing::insert_blank_lines(&source, &missing))?;
        }
    }

    if found_missing {
        return Err(io::Error::other(
            "run cargo format to apply the spacing rules",
        ));
    }

    Ok(())
}

fn rustfmt(root: &Path, manifest: &str, check: bool) -> io::Result<()> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);

    command
        .current_dir(root)
        .args(["fmt", "--all", "--manifest-path", manifest]);

    if check {
        command.arg("--check");
    }

    if !command.status()?.success() {
        return Err(io::Error::other(format!("rustfmt failed for {manifest}")));
    }

    Ok(())
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            collect_rust_files(&path, files)?;
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }

    Ok(())
}
