//! The arguments of Java and of the game: which of a version file apply here, what
//! stands in the place of `${…}`, and how they are told to Java.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Globalization::{
    CP_ACP, CP_UTF8, GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

/// What of the features a version file asks for there can be: a server is joined at once.
const FEATURE: &str = "is_quick_play_multiplayer";
/// The Windows that is told to the rules. Rust runs on none before it.
const WINDOWS: &str = "10.0";
/// The most memory that is given when the PC does not tell how much it has.
const MEMORY_UNKNOWN: u32 = 4096;

/// What Java is told for a version of before 1.13, whose file does not say it.
pub(super) const OLD_JVM: [&str; 7] = [
    // By this name the drivers of Intel know the game.
    "-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump",
    "-Djava.library.path=${natives_directory}",
    "-Dminecraft.launcher.brand=${launcher_name}",
    "-Dminecraft.launcher.version=${launcher_version}",
    "-Dminecraft.client.jar=${primary_jar}",
    "-cp",
    "${classpath}",
];

/// One entry of a list of arguments.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Argument {
    Plain(String),
    Ruled {
        /// None for one that always applies.
        rules: Option<Vec<Rule>>,
        value: Words,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Words {
    One(String),
    Many(Vec<String>),
}

impl Words {
    fn all(&self) -> &[String] {
        match self {
            Words::One(word) => std::slice::from_ref(word),
            Words::Many(words) => words,
        }
    }
}

/// When something of a version file applies.
#[derive(Deserialize)]
pub(super) struct Rule {
    action: String,
    os: Option<System>,
    features: Option<HashMap<String, bool>>,
    /// Conditions of a later day.
    #[serde(flatten)]
    others: HashMap<String, Value>,
}

#[derive(Deserialize)]
struct System {
    name: Option<String>,
    arch: Option<String>,
    version: Option<String>,
    #[serde(rename = "versionRange")]
    range: Option<Range>,
    #[serde(flatten)]
    others: HashMap<String, Value>,
}

/// From a version of the system on, and before another.
#[derive(Deserialize)]
struct Range {
    min: Option<String>,
    max: Option<String>,
    #[serde(flatten)]
    others: HashMap<String, Value>,
}

impl Range {
    /// The largest is not of it: the lists of Mojang name one version as the end of one
    /// range and the beginning of the next, and Java takes only one of the two collectors.
    fn has(&self, windows: [u32; 3]) -> bool {
        let numbers = |text: &str| {
            let parts = text.split('.').map(|part| part.parse().ok());
            parts.collect::<Option<Vec<u32>>>()
        };
        let holds = |bound: &Option<String>, fits: fn(&[u32], &[u32]) -> bool| match bound {
            Some(bound) => numbers(bound).is_some_and(|bound| fits(&windows, &bound)),
            None => true,
        };
        self.others.is_empty()
            && holds(&self.min, |now, bound| now >= bound)
            && holds(&self.max, |now, bound| now < bound)
    }
}

impl Rule {
    /// Whether it speaks of this PC and this start, which `joins` a server. A condition that is not known does
    /// not hold.
    fn holds(&self, joins: bool, windows: [u32; 3]) -> bool {
        let system = self.os.as_ref().is_none_or(|os| {
            os.others.is_empty()
                && os.name.as_ref().is_none_or(|name| name == "windows")
                && os.arch.as_ref().is_none_or(|arch| arch == "x86_64")
                && os.version.as_deref().is_none_or(is_this_windows)
                && os.range.as_ref().is_none_or(|range| range.has(windows))
        });
        let features = self.features.as_ref().is_none_or(|wanted| {
            wanted
                .iter()
                .all(|(name, wanted)| *wanted == (joins && name == FEATURE))
        });
        self.others.is_empty() && system && features
    }
}

/// Whether a pattern of the only form there is, the beginning of a number such as
/// `^10\.`, is that of this Windows.
fn is_this_windows(pattern: &str) -> bool {
    pattern
        .strip_prefix('^')
        .is_some_and(|start| WINDOWS.starts_with(&start.replace(r"\.", ".")))
}

/// Whether what has these rules applies: the last one that holds says it.
pub(super) fn allows(rules: Option<&[Rule]>, joins: bool) -> bool {
    allows_on(rules, joins, this_windows())
}

fn allows_on(rules: Option<&[Rule]>, joins: bool, windows: [u32; 3]) -> bool {
    rules.is_none_or(|rules| {
        let last = rules.iter().rfind(|rule| rule.holds(joins, windows));
        last.is_some_and(|rule| rule.action == "allow")
    })
}

/// The version of this Windows, as it is: others are told an older one.
pub(super) fn this_windows() -> [u32; 3] {
    let mut told = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `told` says its own size and outlives the call, which always works.
    unsafe { RtlGetVersion(&mut told) };
    [told.dwMajorVersion, told.dwMinorVersion, told.dwBuildNumber]
}

/// The arguments of a list that apply.
pub(super) fn chosen(arguments: &[Argument], joins: bool) -> Vec<String> {
    chosen_on(arguments, joins, this_windows())
}

fn chosen_on(arguments: &[Argument], joins: bool, windows: [u32; 3]) -> Vec<String> {
    arguments
        .iter()
        .flat_map(|argument| match argument {
            Argument::Plain(word) => vec![word.clone()],
            Argument::Ruled { rules, value } if allows_on(rules.as_deref(), joins, windows) => {
                value.all().to_vec()
            }
            Argument::Ruled { .. } => Vec::new(),
        })
        .collect()
}

/// The words for Java with exactly one class path, ours, where the first one stood. Of
/// two Java takes the last, and one of a version file could stand there.
pub(super) fn with_our_class_path(words: Vec<String>) -> Vec<String> {
    let ours = ["-cp", "${classpath}"].map(str::to_owned);
    let mut whole = Vec::new();
    let mut at = None;
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        let two = ["-cp", "-classpath", "--class-path"].contains(&word.as_str());
        if two || word.starts_with("--class-path=") {
            at.get_or_insert(whole.len());
            if two {
                words.next();
            }
        } else {
            whole.push(word);
        }
    }
    let at = at.unwrap_or(whole.len());
    whole.splice(at..at, ours);
    whole
}

/// `text` with what `value` tells in the place of each `${name}`, and nothing in that of
/// one it does not know. What is put in is not looked at again.
pub(crate) fn fill<'a>(text: &str, value: impl Fn(&str) -> Option<&'a str>) -> String {
    let mut filled = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        let Some((name, behind)) = after.split_once('}') else {
            break;
        };
        filled.push_str(before);
        filled.push_str(value(name).unwrap_or_default());
        rest = behind;
    }
    filled + rest
}

/// How much memory Java may take: what was chosen, and no more than there is.
pub(super) fn memory(chosen: u32, there: Option<u32>) -> String {
    format!("-Xmx{}M", chosen.min(there.unwrap_or(MEMORY_UNKNOWN)))
}

/// What the options that Mojang lists go by.
#[derive(Clone, Copy)]
pub(super) struct Pc {
    pub windows: [u32; 3],
    /// All that it has, 0 where it does not tell.
    pub memory_mb: u32,
}

/// ZGC and a heap that is touched at the start take their memory at once, and more than
/// `-Xmx` says: about 2 GB were measured. Below this, or for a game that is given more
/// than half of the PC, that would come from Windows and all else that runs.
const TO_SPARE_MB: u32 = 12 * 1024;

/// The options for Java that Mojang lists for a version (`default-user-jvm`), which
/// everything else is told behind. How large the heap is we say ourselves, and beside a
/// collector that is named in `others` none of Mojang's is given. A list with anything
/// else than plain options is left out as a whole.
pub(super) fn of_mojang(list: &Value, pc: Pc, memory_mb: u32, others: &[String]) -> Vec<String> {
    let Ok(list) = Vec::<Argument>::deserialize(list) else {
        return Vec::new();
    };
    let mut words = list.iter().flat_map(|argument| match argument {
        Argument::Plain(word) => std::slice::from_ref(word),
        Argument::Ruled { value, .. } => value.all(),
    });
    if !words.all(|word| is_plain_option(word)) {
        return Vec::new();
    }
    let mut options = chosen_on(&list, false, pc.windows);
    // Java does not start with two.
    if options.iter().filter(|it| names_collector(it)).count() > 1 {
        return Vec::new();
    }
    let is_named = others.iter().any(|it| names_collector(it));
    let is_poor = pc.memory_mb < TO_SPARE_MB || memory_mb > pc.memory_mb / 2;
    options.retain(|option| {
        let name = name_of(option).unwrap_or_default();
        !(sets_memory(option)
            || (is_named && is_of_a_collector(name))
            || (is_poor && (name == "AlwaysPreTouch" || is_of_zgc(name))))
    });
    options
}

/// Whether it is one option of Java's own or one property, which runs nothing and takes
/// nothing of ours.
fn is_plain_option(word: &str) -> bool {
    (word.starts_with("-X") || word.starts_with("-D"))
        && !word.contains(char::is_whitespace)
        && !word.contains("${")
        && (may_be_given(word) || sets_memory(word))
}

/// The name in an option such as `-XX:+Name` or `-XX:Name=1`.
fn name_of(option: &str) -> Option<&str> {
    let name = option.strip_prefix("-XX:")?;
    let name = name.strip_prefix(['+', '-']).unwrap_or(name);
    name.split('=').next()
}

/// Whether it chooses a collector, such as `-XX:+UseZGC`.
fn names_collector(option: &str) -> bool {
    let name = option.strip_prefix("-XX:+Use");
    name.is_some_and(|name| name.ends_with("GC"))
}

fn is_of_zgc(name: &str) -> bool {
    let after = name.strip_prefix('Z').and_then(|it| it.chars().next());
    name == "UseZGC" || after.is_some_and(|it| it.is_ascii_uppercase())
}

fn is_of_a_collector(name: &str) -> bool {
    name.contains("GC")
        || name.starts_with("G1")
        || name.starts_with("Shenandoah")
        || name == "UseStringDeduplication"
        || is_of_zgc(name)
}

/// Whether Java is given an option that the friend or the manager wants. It is one word
/// that is an option by itself, so that it cannot take the next one or the game's place;
/// it runs no program, loads no code and reads no options from elsewhere, and it does
/// not undo the memory.
pub(super) fn may_be_given(option: &str) -> bool {
    /// What an option that is one word begins with.
    const WHOLE: [&str; 9] = [
        "-X",
        "-D",
        "-server",
        "--add-opens=",
        "--add-exports=",
        "--add-modules=",
        "--add-reads=",
        "--enable-native-access=",
        "--enable-preview",
    ];
    const RUNS: [&str; 6] = [
        "-Xrun",
        "-Xbootclasspath",
        "-XX:OnError",
        "-XX:OnOutOfMemoryError",
        "-XX:Flags",
        "-XX:VMOptionsFile",
    ];
    let begins = |with: &[&str]| with.iter().any(|it| option.starts_with(it));
    begins(&WHOLE)
        && !begins(&RUNS)
        && !sets_memory(option)
        && !option.contains(char::is_control)
        && in_code_page(option).is_some()
}

/// Whether an option says how much memory Java takes. That is for the user to choose:
/// one of these could undo it, or keep Java from starting beside it.
fn sets_memory(option: &str) -> bool {
    const SHORT: [&str; 3] = ["-Xmx", "-Xms", "-Xmn"];
    const LONG: [&str; 14] = [
        "ErgoHeapSizeLimit",
        "MaxHeapSize",
        "InitialHeapSize",
        "MinHeapSize",
        "SoftMaxHeapSize",
        "NewSize",
        "MaxNewSize",
        "MaxRAM",
        "MaxRAMPercentage",
        "InitialRAMPercentage",
        "MinRAMPercentage",
        "MaxRAMFraction",
        "InitialRAMFraction",
        "MinRAMFraction",
    ];
    SHORT.iter().any(|it| option.starts_with(it))
        || option == "-XX:+AggressiveHeap"
        || option
            .strip_prefix("-XX:")
            .and_then(|it| it.split_once('='))
            .is_some_and(|(name, _)| LONG.contains(&name))
}

/// A file that `java @file` takes `args` from. Java looks at its bytes and not at its
/// letters, so also a byte that is the half of a letter is written as one of its own.
/// `None` if there is a letter Java could not read.
pub(super) fn file_of(args: &[String]) -> Option<Vec<u8>> {
    let mut file = Vec::new();
    for arg in args {
        file.push(b'"');
        for byte in in_code_page(arg)? {
            match byte {
                b'"' | b'\\' => file.extend([b'\\', byte]),
                b'\n' => file.extend(b"\\n"),
                b'\r' => file.extend(b"\\r"),
                b'\t' => file.extend(b"\\t"),
                0x0c => file.extend(b"\\f"),
                _ => file.push(byte),
            }
        }
        file.extend(b"\"\n");
    }
    Some(file)
}

/// Whether the code page of Windows cannot write `temp`, the user's own Temp.
pub(super) fn is_lacking(temp: &std::path::Path) -> bool {
    !temp
        .to_str()
        .is_some_and(|temp| in_code_page(temp).is_some())
}

/// What Java is told besides where the code page of Windows cannot write the user's own
/// Temp, `temp`: a library that Java, LWJGL or a mod unpacks there could not be loaded
/// again. Those go to `natives`, where the file of a newer version puts them itself, and
/// all else that is temporary to `tmp`. `jvm` is what Java is told already.
pub(super) fn away_from_temp(
    temp: &std::path::Path,
    jvm: &[String],
    natives: &str,
    tmp: &str,
) -> Vec<String> {
    if !is_lacking(temp) {
        return Vec::new();
    }
    let told = |name: &str| {
        let start = format!("-D{name}=");
        jvm.iter().any(|word| word.starts_with(&start))
    };
    [
        ("java.io.tmpdir", tmp),
        ("org.lwjgl.system.SharedLibraryExtractPath", natives),
        ("jna.tmpdir", natives),
        ("io.netty.native.workdir", natives),
    ]
    .into_iter()
    .filter(|(name, _)| !told(name))
    .map(|(name, at)| format!("-D{name}={at}"))
    .collect()
}

/// `text` in the code page of Windows, which is all that Java reads of its command and
/// of a file of arguments. `None` if it lacks a letter.
pub(crate) fn in_code_page(text: &str) -> Option<Vec<u8>> {
    // SAFETY: takes nothing.
    if text.is_ascii() || unsafe { GetACP() } == CP_UTF8 {
        return Some(text.as_bytes().to_vec());
    }
    in_page(CP_ACP, text)
}

fn in_page(page: u32, text: &str) -> Option<Vec<u8>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    // No code page takes more bytes for a unit.
    let mut bytes = vec![0u8; units.len() * 4];
    let mut replaced = 0;
    // SAFETY: both are as long as is said, `replaced` outlives the call, and the default
    // character may be missing.
    let length = unsafe {
        WideCharToMultiByte(
            page,
            WC_NO_BEST_FIT_CHARS,
            units.as_ptr(),
            i32::try_from(units.len()).ok()?,
            bytes.as_mut_ptr(),
            i32::try_from(bytes.len()).ok()?,
            std::ptr::null(),
            &mut replaced,
        )
    };
    if length <= 0 || replaced != 0 {
        return None;
    }
    bytes.truncate(length as usize);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// With a user's name the code page lacks, nothing that Java loads may be unpacked
    /// below the profile.
    #[test]
    fn a_temp_the_code_page_cannot_write_is_not_used_by_java() {
        use std::path::Path;
        let (natives, tmp) = (r"D:\oli\minecraft\natives\1.21", r"D:\oli\tmp\java");
        let usual = Path::new(r"C:\Users\friend\AppData\Local\Temp");
        assert_eq!(
            away_from_temp(usual, &[], natives, tmp),
            Vec::<String>::new()
        );
        // No code page has all of these.
        let lacking = Path::new(r"C:\Users\ผู้ใช้ 名前 имя\AppData\Local\Temp");
        // SAFETY: takes nothing.
        if unsafe { GetACP() } == CP_UTF8 {
            eprintln!("this Windows writes every letter");
            return;
        }
        let told = away_from_temp(lacking, &[], natives, tmp);
        let wanted = [
            format!("-Djava.io.tmpdir={tmp}"),
            format!("-Dorg.lwjgl.system.SharedLibraryExtractPath={natives}"),
            format!("-Djna.tmpdir={natives}"),
            format!("-Dio.netty.native.workdir={natives}"),
        ];
        assert_eq!(told, wanted);
        // What the file of the version says already is not said twice.
        let of_version = [wanted[1].clone(), "-Djna.tmpdir=elsewhere".to_owned()];
        let told = away_from_temp(lacking, &of_version, natives, tmp);
        assert_eq!(told, [wanted[0].clone(), wanted[3].clone()]);
    }

    fn allowed(rules: Value) -> bool {
        let rules: Vec<Rule> = serde_json::from_value(rules).unwrap();
        allows(Some(&rules), true)
    }

    #[test]
    fn rules_speak_of_this_windows() {
        let allow = |os: Value| json!([{"action": "allow", "os": os}]);
        assert!(allows(None, true));
        for (os, holds) in [
            (json!({"name": "windows"}), true),
            (json!({"name": "osx"}), false),
            (json!({"arch": "x86"}), false),
            (json!({"name": "windows", "version": "^10\\."}), true),
            (json!({"name": "windows", "version": "^6\\."}), false),
            (json!({"version": "^10\\.5\\.\\d$"}), false),
            // One we do not know.
            (json!({"name": "windows", "color": "red"}), false),
        ] {
            assert_eq!(allowed(allow(os.clone())), holds, "{os}");
        }
        assert!(!allowed(json!([])));
        assert!(allowed(
            json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}])
        ));
        assert!(!allowed(
            json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "windows"}}])
        ));
        assert!(!allowed(json!([{"action": "allow", "moon": "full"}])));
        assert!(allowed(
            json!([{"action": "allow", "features": {FEATURE: true}}])
        ));
        assert!(!allowed(
            json!([{"action": "allow", "features": {FEATURE: true, "is_demo_user": true}}])
        ));
    }

    /// What the file of 26.4.1 lists.
    fn list() -> Value {
        let allow = |os: Value| json!({"action": "allow", "os": os});
        let windows = |range: Value| allow(json!({"name": "windows", "versionRange": range}));
        json!([
            {"value": [
                "-XX:ErgoHeapSizeLimit=4G",
                "-XX:MaxRAMPercentage=25",
                "-XX:+UseCompactObjectHeaders",
                "-XX:+AlwaysPreTouch",
                "-XX:+UseStringDeduplication",
            ]},
            {
                "rules": [
                    allow(json!({"name": "osx"})),
                    allow(json!({"name": "linux"})),
                    windows(json!({"min": "10.0.17134"})),
                ],
                "value": ["-XX:+UseZGC"],
            },
            {
                "rules": [windows(json!({"max": "10.0.17134"}))],
                "value": [
                    "-XX:+UnlockExperimentalVMOptions",
                    "-XX:+UseG1GC",
                    "-XX:G1NewSizePercent=20",
                    "-XX:G1ReservePercent=20",
                    "-XX:MaxGCPauseMillis=50",
                    "-XX:G1HeapRegionSize=32M",
                ],
            },
        ])
    }

    const WINDOWS_11: [u32; 3] = [10, 0, 26300];
    const PC: Pc = Pc {
        windows: WINDOWS_11,
        memory_mb: 16 * 1024,
    };

    fn given(list: Value, pc: Pc, memory_mb: u32, others: &[&str]) -> Vec<String> {
        let others: Vec<String> = others.iter().map(|it| it.to_string()).collect();
        of_mojang(&list, pc, memory_mb, &others)
    }

    #[test]
    fn what_mojang_lists_goes_by_the_build_of_windows_and_without_its_sizes() {
        let new = [
            "-XX:+UseCompactObjectHeaders",
            "-XX:+AlwaysPreTouch",
            "-XX:+UseStringDeduplication",
            "-XX:+UseZGC",
        ];
        let old = [
            "-XX:+UseCompactObjectHeaders",
            "-XX:+AlwaysPreTouch",
            "-XX:+UseStringDeduplication",
            "-XX:+UnlockExperimentalVMOptions",
            "-XX:+UseG1GC",
            "-XX:G1NewSizePercent=20",
            "-XX:G1ReservePercent=20",
            "-XX:MaxGCPauseMillis=50",
            "-XX:G1HeapRegionSize=32M",
        ];
        for (build, options) in [
            (26300, &new[..]),
            // Never both: Java does not start with two collectors.
            (17134, &new[..]),
            // Windows 10 1709.
            (16299, &old[..]),
        ] {
            let pc = Pc {
                windows: [10, 0, build],
                ..PC
            };
            assert_eq!(given(list(), pc, 4096, &[]), options, "{build}");
        }
    }

    #[test]
    fn a_range_of_versions_is_compared_by_its_numbers() {
        let holds = |range: Value| {
            let os = json!({"name": "windows", "versionRange": range});
            let rules = json!([{"action": "allow", "os": os}]);
            let rules: Vec<Rule> = serde_json::from_value(rules).unwrap();
            allows_on(Some(&rules), true, [10, 0, 9000])
        };
        for (range, is_in) in [
            (json!({"min": "10.0.17134"}), false),
            (json!({"min": "10.0.9000"}), true),
            (json!({"min": "10"}), true),
            (json!({"max": "10.0.9000"}), false),
            (json!({"max": "10.0.17134"}), true),
            (json!({"min": "6.1", "max": "10.0.9001"}), true),
            (json!({"min": "6.1", "max": "10"}), false),
            (json!({}), true),
            // One we do not know.
            (json!({"min": "ten"}), false),
            (json!({"min": "10", "but": "10.0.9000"}), false),
        ] {
            assert_eq!(holds(range.clone()), is_in, "{range}");
        }
    }

    #[test]
    fn who_names_a_collector_gets_none_of_mojangs() {
        let without = ["-XX:+UseCompactObjectHeaders", "-XX:+AlwaysPreTouch"];
        assert_eq!(given(list(), PC, 4096, &["-XX:+UseSerialGC"]), without);
        let old = Pc {
            windows: [10, 0, 16299],
            ..PC
        };
        let unlocked = [&without[..], &["-XX:+UnlockExperimentalVMOptions"]].concat();
        assert_eq!(
            given(list(), old, 4096, &["-Da=b", "-XX:+UseG1GC"]),
            unlocked
        );
        // One that is only turned off, or another option, names none.
        for other in ["-XX:-UseZGC", "-XX:+UseLargePages", "-XX:ConcGCThreads=2"] {
            assert_eq!(given(list(), PC, 4096, &[other]).len(), 4, "{other}");
        }
    }

    #[test]
    fn a_pc_without_memory_to_spare_gets_nothing_that_takes_more_of_it() {
        let rest = [
            "-XX:+UseCompactObjectHeaders",
            "-XX:+UseStringDeduplication",
        ];
        for (there, chosen, is_poor) in [
            (16 * 1024, 8 * 1024, false),
            (16 * 1024, 8 * 1024 + 1, true),
            (12 * 1024, 4096, false),
            (12 * 1024 - 1, 2048, true),
            // It does not tell.
            (0, 2048, true),
        ] {
            let pc = Pc {
                memory_mb: there,
                ..PC
            };
            let options = given(list(), pc, chosen, &[]);
            assert_eq!(options == rest, is_poor, "{there} {chosen}: {options:?}");
            assert!(is_poor || options.len() == 4);
        }
    }

    #[test]
    fn a_list_with_anything_but_plain_options_is_left_out() {
        for odd in [
            json!("--add-modules=x"),
            json!("-cp"),
            json!("a.Main"),
            json!("-XX:OnError=calc"),
            json!("-Xbootclasspath/a:x.jar"),
            json!("-Dpath=${classpath}"),
            json!("-Da=b c"),
            json!("-Da=b\n-Dc=d"),
            json!(""),
            json!({"value": ["-Da=b", "x"]}),
            json!({"value": 7}),
            json!(7),
            // Another system's, too.
            json!({"rules": [{"action": "allow", "os": {"name": "osx"}}], "value": "-agentlib:x"}),
        ] {
            let mut list = list();
            list.as_array_mut().unwrap().push(odd.clone());
            assert_eq!(given(list, PC, 4096, &[]), [""; 0], "{odd}");
        }
        let two = json!(["-XX:+UseZGC", "-XX:+UseG1GC"]);
        assert_eq!(given(two, PC, 4096, &[]), [""; 0]);
        assert_eq!(given(json!("-XX:+UseZGC"), PC, 4096, &[]), [""; 0]);
        assert_eq!(given(json!(["-Da=b"]), PC, 4096, &[]), ["-Da=b"]);
    }

    #[test]
    fn this_windows_tells_its_build() {
        let [major, _, build] = this_windows();
        assert!(major >= 10 && build > 10_000, "{major} {build}");
    }

    #[test]
    fn what_is_filled_in_is_not_filled_in_again() {
        let value = |name: &str| match name {
            "a" => Some("${b}"),
            "b" => Some("secret"),
            _ => None,
        };
        assert_eq!(fill("x${a}y${b}z${c}!", value), "x${b}ysecretz!");
        for text in ["$", "${a", "}{", "$a", ""] {
            assert_eq!(fill(text, value), text);
        }
    }

    #[test]
    fn the_memory_is_what_was_chosen_and_no_more_than_there_is() {
        assert_eq!(memory(2048, Some(8192)), "-Xmx2048M");
        assert_eq!(memory(16_384, Some(8192)), "-Xmx8192M");
        assert_eq!(memory(16_384, None), "-Xmx4096M");
    }

    #[test]
    fn an_option_that_sets_the_memory_is_not_given() {
        for option in [
            "-Xmx8G",
            "-Xms8G",
            "-Xmn1G",
            "-mx8G",
            "-ms8G",
            "-XX:MaxHeapSize=8G",
            "-XX:InitialHeapSize=8G",
            "-XX:MinHeapSize=8G",
            "-XX:SoftMaxHeapSize=8G",
            "-XX:MaxRAMPercentage=90",
            "-XX:InitialRAMPercentage=9",
            "-XX:MinRAMPercentage=9",
            "-XX:MaxRAMFraction=1",
            "-XX:MaxRAM=64G",
            "-XX:+AggressiveHeap",
            "-XX:NewSize=1G",
            "-XX:MaxNewSize=1G",
        ] {
            assert!(!may_be_given(option), "{option}");
        }
        for option in [
            "-Xss2M",
            "-XX:G1NewSizePercent=30",
            "-XX:G1HeapRegionSize=8M",
            "-XX:+UseG1GC",
        ] {
            assert!(may_be_given(option), "{option}");
        }
    }

    #[test]
    fn a_file_of_arguments_keeps_each_as_it_is() {
        let args = ["a b", r"C:\new", "say \"hi\"", "", "#1", "x\ny"].map(String::from);
        let file = file_of(&args).unwrap();
        assert_eq!(
            String::from_utf8(file).unwrap(),
            "\"a b\"\n\"C:\\\\new\"\n\"say \\\"hi\\\"\"\n\"\"\n\"#1\"\n\"x\\ny\"\n"
        );
    }

    #[test]
    fn a_letter_the_code_page_lacks_is_told() {
        assert_eq!(in_page(949, "가a").unwrap(), b"\xb0\xa1a");
        assert_eq!(in_page(1252, "가"), None);
        // Not one that only looks alike.
        assert_eq!(in_page(1252, "\u{ff21}"), None);
    }
}
