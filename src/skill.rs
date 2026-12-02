use std::{io, io::Write, path::PathBuf};

use clap::Subcommand;

use crate::{Result, output, runtime::home};

const GUIDE: &str = include_str!("skill.md");
const STUB: &str = "---\nname: starlex\ndescription: Read and navigate the Starlex EPUB library and manage anchored notes.\nstarlex-stub: \"1\"\n---\n\nRun `starlex __internal skill` for the agent guide matching this binary.\n";

#[derive(Subcommand)]
pub(crate) enum Action {
    Setup,
    Status,
    Show,
    Remove,
}

pub(crate) fn show() -> Result<()> {
    Ok(io::stdout().lock().write_all(GUIDE.as_bytes())?)
}

fn targets() -> Result<Vec<PathBuf>> {
    let root = home()?;
    let mut paths = vec![root.join(".agents/skills/starlex/SKILL.md")];
    if fs_err::metadata(root.join(".claude")).is_ok_and(|info| info.is_dir()) {
        paths.push(root.join(".claude/skills/starlex/SKILL.md"));
    }
    Ok(paths)
}

pub(crate) fn run(action: &Action) -> Result<()> {
    if matches!(*action, Action::Show) {
        return show();
    }
    for path in targets()? {
        let installed = match fs_err::read_to_string(&path) {
            Ok(contents) if contents.lines().any(|line| line == "starlex-stub: \"1\"") => true,
            Ok(_) if matches!(*action, Action::Setup | Action::Remove) => {
                return Err(
                    format!("Existing skill at {} is managed separately", path.display()).into(),
                );
            }
            Ok(_) => false,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        match *action {
            Action::Setup => {
                fs_err::create_dir_all(path.parent().ok_or("Missing skill directory")?)?;
                fs_err::write(&path, STUB)?;
                output(&format!("installed {}", path.display()))?;
            }
            Action::Status => {
                let state = if installed { "installed" } else { "missing" };
                output(&format!("{state} {}", path.display()))?;
            }
            Action::Remove if installed => {
                fs_err::remove_file(&path)?;
                output(&format!("removed {}", path.display()))?;
            }
            Action::Remove | Action::Show => {}
        }
    }
    Ok(())
}
