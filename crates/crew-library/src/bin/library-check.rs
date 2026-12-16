use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: library-check [--root <library dir>] [--check|--write]";

fn main() -> ExitCode {
    let mut root = PathBuf::from("library");
    let mut write = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => match args.next() {
                Some(dir) => root = PathBuf::from(dir),
                None => return usage(),
            },
            "--check" => write = false,
            "--write" => write = true,
            _ => return usage(),
        }
    }
    let result = if write {
        crew_library::write_index(&root)
    } else {
        crew_library::check_dir(&root).map(|_| ())
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problems) => {
            for p in problems {
                eprintln!("{p}");
            }
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}
