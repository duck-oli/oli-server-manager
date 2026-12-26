//! What Java is told when it starts a server.

use crate::install::{Log4jFix, log4j_fix, relative};
use crate::model::{LaunchSpec, ServerConfig};
use crate::provider::bad_answer;
use crate::{Error, Result};

/// Where the paths checked here come from, for errors.
pub(super) const SOURCE: &str = "server.json";
/// UTF-8 whatever this Windows uses, and a console that is a pipe.
const FIXED: [&str; 8] = [
    "-Dfile.encoding=UTF-8",
    "-Dstdin.encoding=UTF-8",
    "-Dstdout.encoding=UTF-8",
    "-Dstderr.encoding=UTF-8",
    "-Dsun.stdout.encoding=UTF-8",
    "-Dsun.stderr.encoding=UTF-8",
    "-Dterminal.jline=false",
    "-Dterminal.ansi=false",
];

/// Everything after `java.exe`. `agent` is a whole `-javaagent` option.
///
/// Files are refused if they are written so that they lie outside the server's
/// folder, the argument files among the user's own options included.
pub fn command_line(cfg: &ServerConfig, agent: Option<&str>) -> Result<Vec<String>> {
    let memory = cfg.memory_mb;
    let mut line = vec![format!("-Xms{memory}M"), format!("-Xmx{memory}M")];
    line.extend(FIXED.map(String::from));
    match log4j_fix(cfg.kind, &cfg.game) {
        Some(Log4jFix::ConfigFile { artifact }) => {
            let name = artifact.file_name;
            line.push(format!("-Dlog4j.configurationFile={name}"));
        }
        Some(Log4jFix::Flag) => line.push("-Dlog4j2.formatMsgNoLookups=true".to_string()),
        None => {}
    }
    line.extend(agent.map(String::from));
    let own = split_args(&cfg.jvm_args)?;
    for file in arg_files(&own) {
        relative(file, SOURCE)?;
    }
    line.extend(own);
    match &cfg.launch {
        LaunchSpec::Jar { file } => line.extend(["-jar".to_string(), launch_file(file)?]),
        LaunchSpec::ArgFiles { files } => {
            for file in files {
                line.push(format!("@{}", launch_file(file)?));
            }
        }
    }
    line.push("nogui".to_string());
    Ok(line)
}

/// The argument files that options name.
pub(super) fn arg_files(args: &[String]) -> impl Iterator<Item = &str> {
    args.iter().filter_map(|arg| arg.strip_prefix('@'))
}

fn launch_file(file: &str) -> Result<String> {
    // Java reads a name that starts so as something else.
    if file.starts_with(['-', '@']) {
        return Err(bad_answer(SOURCE, format!("unusable path {file:?}")));
    }
    relative(file, SOURCE)
}

/// Splits what the user wrote at its spaces and line breaks. Double quotes keep
/// what is between them together, and a backslash is just that: paths have them.
pub fn split_args(s: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quoted = false;
    for c in s.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if c.is_whitespace() && !quoted {
            args.push(std::mem::take(&mut arg));
        } else {
            arg.push(c);
        }
    }
    if quoted {
        return Err(Error::BadValue {
            key: "jvm_args".to_string(),
            reason: "a quote is not closed",
        });
    }
    args.push(arg);
    // Java would take an empty one for the name of the program.
    args.retain(|arg| !arg.is_empty());
    Ok(args)
}
