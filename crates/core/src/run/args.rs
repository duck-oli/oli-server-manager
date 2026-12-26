//! What Java is told when it starts a server.

use std::path::Path;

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
    let memory = [format!("-Xms{memory}M"), format!("-Xmx{memory}M")];
    let mut launch = launch_args(&cfg.launch)?;
    // Argument files before the one with the program, such as Forge's
    // `user_jvm_args.txt`, may name a memory of their own: ours comes after them,
    // so that it counts. So do all the other options that are set in this app, on
    // purpose. A jar is started from two words, which stay together.
    let first = match &cfg.launch {
        LaunchSpec::ArgFiles { files } => files.len().saturating_sub(1),
        LaunchSpec::Jar { .. } => 0,
    };
    let program = launch.split_off(first);
    let mut line = if first == 0 {
        memory.to_vec()
    } else {
        Vec::new()
    };
    line.extend(base_options(cfg));
    line.extend(agent.map(String::from));
    if first > 0 {
        line.append(&mut launch);
        line.extend(memory);
    }
    let own = split_args(&cfg.jvm_args)?;
    for file in arg_files(&own) {
        relative(file, SOURCE)?;
    }
    line.extend(own);
    line.extend(program);
    line.push("nogui".to_string());
    Ok(line)
}

/// What Java is told about the server itself, whatever the run is for: UTF-8, a
/// console that is a pipe and what closes the hole in an old Log4j.
pub(crate) fn base_options(cfg: &ServerConfig) -> Vec<String> {
    let mut options = FIXED.map(String::from).to_vec();
    match log4j_fix(cfg.kind, &cfg.game) {
        Some(Log4jFix::ConfigFile { artifact }) => {
            let name = artifact.file_name;
            options.push(format!("-Dlog4j.configurationFile={name}"));
        }
        Some(Log4jFix::Flag) => options.push("-Dlog4j2.formatMsgNoLookups=true".to_string()),
        None => {}
    }
    options
}

/// What starts the server: its jar or its argument files.
pub(crate) fn launch_args(launch: &LaunchSpec) -> Result<Vec<String>> {
    match launch {
        LaunchSpec::Jar { file } => Ok(vec!["-jar".to_string(), launch_file(file)?]),
        LaunchSpec::ArgFiles { files } => files
            .iter()
            .map(|file| Ok(format!("@{}", launch_file(file)?)))
            .collect(),
    }
}

/// The argument files that options name.
pub(super) fn arg_files(args: &[String]) -> impl Iterator<Item = &str> {
    args.iter().filter_map(|arg| arg.strip_prefix('@'))
}

/// Whether one of these words is an option that does not go with an agent. Java then
/// does without an archive of classes and complains in the console, or does not start,
/// and with fewer modules it may lack what the agent needs.
pub(super) fn exclude_agents(words: &[String]) -> bool {
    // With all that begins so.
    let beginnings = [
        "-XX:AOT",
        "-Xshare:",
        "-XX:SharedArchiveFile=",
        "-XX:ArchiveClassesAtExit=",
        "--limit-modules=",
    ];
    let whole = [
        "-XX:+AutoCreateSharedArchive",
        "-XX:+RecordDynamicDumpInfo",
        // `-Xshare:on` for Java before 19.
        "-XX:+RequireSharedSpaces",
        "--limit-modules",
    ];
    words.iter().any(|word| {
        whole.contains(&word.as_str()) || beginnings.iter().any(|name| word.starts_with(name))
    })
}

/// The longest command line Windows takes, in UTF-16 units, the zero at its end
/// included.
const MAX_LINE: usize = 32_767;

/// Whether Windows surely takes these arguments for `exe`. Counts what quoting may add
/// at most: a pair of quotes for each, and a backslash before each of its quotes and
/// backslashes.
pub(super) fn fits_windows(exe: &Path, args: &[String]) -> bool {
    let length = |text: &str| {
        let doubled = text.bytes().filter(|byte| matches!(byte, b'"' | b'\\'));
        // With the space or zero that follows.
        text.encode_utf16().count() + doubled.count() + 3
    };
    let exe = length(&exe.to_string_lossy());
    exe + args.iter().map(|arg| length(arg)).sum::<usize>() <= MAX_LINE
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_count_for_the_length_of_the_line() {
        let exe = Path::new("java.exe");
        // `"java.exe" ` and `"..."` with the zero.
        let room = MAX_LINE - 11 - 3;
        let fits = |arg: String| fits_windows(exe, &[arg]);
        assert!(fits("x".repeat(room)));
        assert!(!fits("x".repeat(room + 1)));
        assert!(fits("가".repeat(room)));
        assert!(!fits("😀".repeat(room / 2 + 1)));
        for doubled in ["\\", "\""] {
            assert!(fits(doubled.repeat(room / 2)));
            assert!(!fits(doubled.repeat(room / 2 + 1)));
        }
    }
}
