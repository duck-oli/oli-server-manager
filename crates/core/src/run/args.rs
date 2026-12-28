//! What Java is told when it starts a server.

use std::path::Path;

use crate::install::{log4j_option, relative};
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
    let own = split_args(&cfg.jvm_args)?;
    validate_jvm_operands(&own)?;
    for file in arg_files(&own) {
        relative(file, SOURCE)?;
    }
    let memory = cfg.memory_mb;
    let memory = [format!("-Xms{memory}M"), format!("-Xmx{memory}M")];
    // Argument files before the one with the program, such as Forge's
    // `user_jvm_args.txt`, may name a memory of their own: ours comes after them,
    // so that it counts. So do all the other options that are set in this app, on
    // purpose.
    let (before, program) = launch_args(&cfg.launch)?;
    let mut line = if before.is_empty() {
        memory.to_vec()
    } else {
        Vec::new()
    };
    line.extend(base_options());
    line.extend(agent.map(String::from));
    if !before.is_empty() {
        line.extend(before);
        line.extend(memory);
    }
    line.extend(own);
    // After all that could say otherwise.
    line.extend(log4j_option(cfg));
    line.extend(program);
    line.push("nogui".to_string());
    Ok(line)
}

/// What Java is told whatever server it runs: UTF-8, and a console that is a pipe.
pub(crate) fn base_options() -> impl Iterator<Item = String> {
    FIXED.into_iter().map(String::from)
}

/// What starts the server: its jar or its argument files. The first part is the files
/// before the one with the program, the second the program. Options go between them.
pub(crate) fn launch_args(launch: &LaunchSpec) -> Result<(Vec<String>, Vec<String>)> {
    match launch {
        LaunchSpec::Jar { file } => Ok((Vec::new(), vec!["-jar".to_string(), launch_file(file)?])),
        LaunchSpec::ArgFiles { files } => {
            let mut files = files
                .iter()
                .map(|file| Ok(format!("@{}", launch_file(file)?)))
                .collect::<Result<Vec<_>>>()?;
            let program = files.split_off(files.len().saturating_sub(1));
            Ok((files, program))
        }
    }
}

/// The argument files that options name.
pub(crate) fn arg_files(args: &[String]) -> impl Iterator<Item = &str> {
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

/// Checks that a launcher option cannot consume arguments appended by the app.
pub fn validate_jvm_operands(args: &[String]) -> Result<()> {
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if takes_operand(word) && words.next().is_none() {
            return Err(Error::BadValue {
                key: "jvm_args".to_string(),
                reason: "a Java launcher option is missing its value",
            });
        }
    }
    Ok(())
}

/// Options the OpenJDK launcher recognizes with a separate operand.
fn takes_operand(word: &str) -> bool {
    matches!(
        word,
        "-cp"
            | "-classpath"
            | "--class-path"
            | "-jar"
            | "-m"
            | "--module"
            | "-d"
            | "--describe-module"
            | "--source"
            | "-p"
            | "--module-path"
            | "--upgrade-module-path"
            | "--add-modules"
            | "--enable-native-access"
            | "--limit-modules"
            | "--add-exports"
            | "--add-opens"
            | "--add-reads"
            | "--patch-module"
            | "--enable-final-field-mutation"
            | "--illegal-native-access"
            | "--illegal-final-field-mutation"
            | "--sun-misc-unsafe-memory-access"
            | "--finalization"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_value_launcher_options_cannot_consume_the_next_app_argument() {
        let validate = |s: &str| validate_jvm_operands(&split_args(s).unwrap());
        for option in [
            "-cp",
            "-classpath",
            "--class-path",
            "-jar",
            "-m",
            "--module",
            "-d",
            "--describe-module",
            "--source",
            "-p",
            "--module-path",
            "--upgrade-module-path",
            "--add-modules",
            "--enable-native-access",
            "--limit-modules",
            "--add-exports",
            "--add-opens",
            "--add-reads",
            "--patch-module",
            "--enable-final-field-mutation",
            "--illegal-native-access",
            "--illegal-final-field-mutation",
            "--sun-misc-unsafe-memory-access",
            "--finalization",
        ] {
            assert!(
                matches!(validate(&format!("-Xmx1G {option}")), Err(Error::BadValue { key, .. }) if key == "jvm_args")
            );
            validate(&format!(r#"{option} "some value" -Dvalid=true"#)).unwrap();
        }
        validate("--add-opens=java.base/java.lang=ALL-UNNAMED").unwrap();
        validate("-Dlabel=-cp").unwrap();
        validate("-cp -legacy-classes").unwrap();
    }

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
