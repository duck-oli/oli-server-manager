//! Which of the options a manager recommends for Java reach a friend's game.
//!
//! Java has many ways to start a program, to load code and to write a file, and
//! more with every version. So what passes is listed, not what is refused: flags
//! that tune the memory and the collector, each with the values that Java takes,
//! and properties of the loaders. None names a file, an address or a command. The
//! memory itself has a field of its own, which the friend may change, so `-Xmx`
//! and `-Xms` do not pass.

/// Only `-XX:+Name`: turned off, it has Java keep a file of what it measures.
const ON_ONLY: &[&str] = &["PerfDisableSharedMem"];
/// `-XX:+Name` and `-XX:-Name`.
const SWITCHES: &[&str] = &[
    "AlwaysActAsServerClassMachine",
    "AlwaysPreTouch",
    "CMSClassUnloadingEnabled",
    "CMSParallelRemarkEnabled",
    "ClassUnloading",
    "DisableExplicitGC",
    "DoEscapeAnalysis",
    "EliminateLocks",
    "ExitOnOutOfMemoryError",
    "ExplicitGCInvokesConcurrent",
    "G1UseAdaptiveIHOP",
    "IgnoreUnrecognizedVMOptions",
    "OmitStackTraceInFastThrow",
    "OptimizeStringConcat",
    "ParallelRefProcEnabled",
    "RangeCheckElimination",
    "ScavengeBeforeFullGC",
    "SegmentedCodeCache",
    "UnlockDiagnosticVMOptions",
    "UnlockExperimentalVMOptions",
    "UseAES",
    "UseAESIntrinsics",
    "UseAdaptiveSizePolicy",
    "UseBiasedLocking",
    "UseCMSInitiatingOccupancyOnly",
    "UseCodeCacheFlushing",
    "UseCompactObjectHeaders",
    "UseCompressedOops",
    "UseConcMarkSweepGC",
    "UseCriticalJavaThreadPriority",
    "UseDynamicNumberOfGCThreads",
    "UseFMA",
    "UseFPUForSpill",
    "UseFastAccessorMethods",
    "UseG1GC",
    "UseInlineCaches",
    "UseLargePages",
    "UseLoopPredicate",
    "UseNUMA",
    "UseNewLongCompare",
    "UseParNewGC",
    "UseParallelGC",
    "UseParallelOldGC",
    "UseSerialGC",
    "UseShenandoahGC",
    "UseStringCache",
    "UseStringDeduplication",
    "UseSuperWord",
    "UseThreadPriorities",
    "UseTransparentHugePages",
    "UseVectorCmov",
    "UseZGC",
    "ZGenerational",
    "ZProactive",
    "ZUncommit",
];
const K: u64 = 1 << 10;
const M: u64 = 1 << 20;
const G: u64 = 1 << 30;

/// `-XX:Name=` with a count, a percentage or a time, and the least and the most
/// it is taken with.
const COUNTS: &[(&str, u64, u64)] = &[
    ("AllocatePrefetchStyle", 0, 3),
    ("CMSInitiatingOccupancyFraction", 0, 100),
    ("ConcGCThreads", 1, 64),
    ("FreqInlineSize", 1, 10_000),
    ("G1HeapWastePercent", 0, 100),
    ("G1MaxNewSizePercent", 0, 100),
    ("G1MixedGCCountTarget", 1, 1_000),
    ("G1MixedGCLiveThresholdPercent", 0, 100),
    ("G1NewSizePercent", 0, 100),
    ("G1RSetUpdatingPauseTimePercent", 0, 100),
    ("G1ReservePercent", 0, 50),
    ("GCPauseIntervalMillis", 1, 100_000),
    ("GCTimeRatio", 0, 1_000),
    ("InitiatingHeapOccupancyPercent", 0, 100),
    ("MaxGCPauseMillis", 1, 10_000),
    ("MaxHeapFreeRatio", 0, 100),
    ("MaxInlineLevel", 1, 64),
    ("MaxInlineSize", 1, 2_000),
    ("MaxTenuringThreshold", 0, 15),
    ("MinHeapFreeRatio", 0, 100),
    ("NewRatio", 1, 100),
    ("NmethodSweepActivity", 1, 2_000),
    ("ParallelGCThreads", 1, 64),
    ("SoftRefLRUPolicyMSPerMB", 0, 100_000),
    ("SurvivorRatio", 1, 1_000),
    ("TargetSurvivorRatio", 0, 100),
    ("ThreadPriorityPolicy", 0, 1),
    ("ZAllocationSpikeTolerance", 1, 100),
    ("ZCollectionInterval", 0, 3_600),
    ("ZUncommitDelay", 0, 86_400),
];
/// `-XX:Name=` with a size, and the least and the most bytes of it.
const SIZES: &[(&str, u64, u64)] = &[
    ("G1HeapRegionSize", M, 32 * M),
    ("MaxDirectMemorySize", 64 * M, 16 * G),
    ("MaxMetaspaceSize", 128 * M, 4 * G),
    ("MaxNewSize", M, 16 * G),
    ("MetaspaceSize", 16 * M, 2 * G),
    ("NewSize", M, 16 * G),
    ("NonNMethodCodeHeapSize", 5 * M, 64 * M),
    ("NonProfiledCodeHeapSize", 32 * M, 512 * M),
    ("ProfiledCodeHeapSize", 32 * M, 512 * M),
    ("ReservedCodeCacheSize", 48 * M, G),
    ("SoftMaxHeapSize", 256 * M, 64 * G),
];
/// The properties of the loaders that pass, each looked up in what reads it: how long
/// they wait, and what they show. Many others load code, answer a question in the
/// player's place or leave out a backup, so none passes by how its name begins.
const TIMES: &[(&str, u64, u64)] = &[
    ("fml.loginTimeout", 1, 72_000),
    ("fml.readTimeout", 1, 3_600),
    ("forge.readTimeout", 1, 3_600),
    ("neoforge.readTimeout", 1, 3_600),
];
const PROPERTIES: &[(&str, &[&str])] = &[
    ("fml.disableScanTimeout", &["true", "false"]),
    ("fml.earlyprogresswindow", &["true", "false"]),
    (
        "forge.logging.console.level",
        &["trace", "debug", "info", "warn", "error", "fatal"],
    ),
];
/// `-XX:Name=` with a word, and the words there are.
const WORDS: &[(&str, &[&str])] = &[
    (
        "ShenandoahGCHeuristics",
        &["adaptive", "static", "compact", "aggressive"],
    ),
    (
        "ShenandoahGCMode",
        &["satb", "iu", "passive", "generational"],
    ),
];

/// Whether a friend's game may be given this option from the manager.
///
/// A space, a quote or anything else that a launcher could split at passes none
/// of these, so one that passes is one option.
pub fn jvm_allowed(option: &str) -> bool {
    if let Some(flag) = option.strip_prefix("-XX:") {
        return is_allowed_flag(flag);
    }
    if let Some(property) = option.strip_prefix("-D") {
        return property
            .split_once('=')
            .is_some_and(|(name, value)| is_allowed_property(name, value));
    }
    false
}

fn is_allowed_flag(flag: &str) -> bool {
    if let Some(name) = flag.strip_prefix('+') {
        return SWITCHES.contains(&name) || ON_ONLY.contains(&name);
    }
    if let Some(name) = flag.strip_prefix('-') {
        return SWITCHES.contains(&name);
    }
    let Some((name, value)) = flag.split_once('=') else {
        return false;
    };
    let within = |table: &[(&str, u64, u64)], number| {
        table
            .iter()
            .any(|&(one, least, most)| one == name && is_within(number, least, most))
    };
    within(COUNTS, count(value))
        || within(SIZES, size(value))
        || WORDS
            .iter()
            .any(|&(one, words)| one == name && words.contains(&value))
}

fn is_allowed_property(name: &str, value: &str) -> bool {
    TIMES
        .iter()
        .any(|&(one, least, most)| one == name && is_within(count(value), least, most))
        || PROPERTIES
            .iter()
            .any(|&(one, words)| one == name && words.contains(&value))
}

fn is_within(number: Option<u64>, least: u64, most: u64) -> bool {
    number.is_some_and(|number| (least..=most).contains(&number))
}

/// Digits and nothing else.
fn count(value: &str) -> Option<u64> {
    let digits = (1..=12).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| value.parse().ok()).flatten()
}

/// The bytes of a count with the letter of a unit, or without.
fn size(value: &str) -> Option<u64> {
    let (digits, unit) = match value.as_bytes().last()? {
        b'k' | b'K' => (&value[..value.len() - 1], K),
        b'm' | b'M' => (&value[..value.len() - 1], M),
        b'g' | b'G' => (&value[..value.len() - 1], G),
        b't' | b'T' => (&value[..value.len() - 1], G * K),
        _ => (value, 1),
    };
    count(digits)?.checked_mul(unit)
}

/// What of `options` a friend's game is given.
pub(crate) fn allowed(options: &[String]) -> Vec<String> {
    options
        .iter()
        .map(|option| option.trim())
        .filter(|option| jvm_allowed(option))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_that_start_a_program_do_not_pass() {
        let refused = [
            // Loads code.
            "-javaagent:a.jar",
            "-javaagent:mods/a.jar=x",
            "-JavaAgent:a.jar",
            "-JAVAAGENT:a.jar",
            "-agentlib:jdwp=transport=dt_socket,server=y,address=5005",
            "-agentpath:C:/a.dll",
            "-Xrunjdwp:transport=dt_socket",
            "-Xbootclasspath/a:a.jar",
            "-Xbootclasspath:a.jar",
            "-Xdebug",
            "-cp",
            "-cp=a.jar",
            "-classpath",
            "--class-path=a.jar",
            "-jar",
            "a.jar",
            "-p",
            "--module-path=mods",
            "--upgrade-module-path=mods",
            "--patch-module=java.base=a.jar",
            "-m",
            "--module=a/b",
            "--add-modules=ALL-MODULE-PATH",
            "--add-modules",
            // A main class, or the value of the option before.
            "com.example.Main",
            "Main",
            // Runs a program.
            "-XX:OnError=calc.exe",
            "-XX:OnOutOfMemoryError=calc.exe",
            "-XX:onerror=calc.exe",
            // Reads more options.
            "@args.txt",
            "@",
            "-XX:Flags=a.txt",
            "-XX:VMOptionsFile=a.txt",
            "-XX:+ReadVMOptionsFile",
            "-XX:SharedArchiveFile=a.jsa",
            "-XX:ArchiveClassesAtExit=a.jsa",
            "-XX:AOTCache=a.aot",
            "-XX:CompileCommandFile=a",
            "-XX:CompileCommand=print,*.*",
            // Writes a file.
            "-Xloggc:a.log",
            "-Xlog:gc*:file=a.log",
            "-XX:ErrorFile=a.log",
            "-XX:HeapDumpPath=a.hprof",
            "-XX:+HeapDumpOnOutOfMemoryError",
            "-XX:LogFile=a.log",
            "-XX:+LogVMOutput",
            "-XX:+LogCompilation",
            "-XX:StartFlightRecording=filename=a.jfr",
            "-XX:+FlightRecorder",
            // Loads code or sends what is secret elsewhere.
            "-Djava.library.path=mods",
            "-Djava.class.path=a.jar",
            "-Djava.system.class.loader=a.B",
            "-Djava.ext.dirs=mods",
            "-Djna.library.path=mods",
            "-Dorg.lwjgl.librarypath=mods",
            "-Dfabric.addMods=a.jar",
            "-Dfml.coreMods.load=a.B",
            "-Dlog4j.configurationFile=http://example.com/a.xml",
            "-Dlog4j2.formatMsgNoLookups=false",
            "-Dcom.sun.management.jmxremote.port=9000",
            "-Dcom.sun.jndi.rmi.object.trustURLCodebase=true",
            "-Dminecraft.api.session.host=https://example.com",
            "-Dminecraft.api.auth.host=https://example.com",
            "-Dhttp.proxyHost=example.com",
            "-Djavax.net.ssl.trustStore=a",
            "-Duser.home=C:/",
            "-Djava.io.tmpdir=C:/",
            "-Dfile.encoding=../a",
            "-Duser.language=",
            "-Dusing.aikars.flags=https://example.com",
            "-D",
            "-D=a",
            // Two options in one, as a launcher that splits at spaces would read.
            "-XX:+UseG1GC -javaagent:a.jar",
            "-Xss1M\t-javaagent:a.jar",
            "-Xmn1G\n@a",
            "-Dfile.encoding=UTF-8 -jar",
            "\"-javaagent:a.jar\"",
            // A value that is not a number.
            "-XX:MaxGCPauseMillis=",
            "-XX:MaxGCPauseMillis=a.log",
            "-XX:G1HeapRegionSize=8M/..",
            "-XX:G1HeapRegionSize=M",
            "-XX:ShenandoahGCMode=../a",
            "-Xss",
            "-Xss1MB",
            "-Xmn-1",
            "-Xmn1234567890123",
            // What the memory of its own says.
            "-Xmx4G",
            "-Xms4G",
            "-XX:MaxHeapSize=4g",
            // For others than the makers of the loaders, also harmless ones.
            "-Djava.net.preferIPv4Stack=true",
            "-Dfile.encoding=UTF-8",
            "-Duser.language=en",
            "-Dlog4j2.formatMsgNoLookups=true",
            "-Daikars.new.flags=true",
            "-Dfmlx.a=b",
            "-Dfml=b",
            "-Dfml.=b",
            "-Dforge.logging.file=a.log",
            "-Dfml.earlyWindow=C:a",
            "-Dfml.earlyWindow=a/b",
            "-Dfml.earlyWindow=a\\b",
            "-Dfml.earlyWindow=a b",
            "-Dfml.earlyWindow=",
            "-Dfml.earlyWindow",
            "-Dfml.pluginLayerLibraries=a.jar",
            "-Dfml.debugClassPatchManager=true",
            // Answers a question in the player's place, or leaves out the backup of a
            // world that is changed for good.
            "-Dfml.queryResult=confirm",
            "-Dfml.queryResult=cancel",
            "-Dfml.doNotBackup=true",
            // Read by one of the loaders too, and none of the manager's business.
            "-Dfml.modFolders=a",
            "-Dfml.modStates=a",
            "-Dfml.skipContainedDeps=a",
            "-Dfml.enableJsonAnnotations=true",
            "-Dforge.lib_folder=a",
            "-Dforge.enable_auto_mod_movement=true",
            "-Dforge.disableVanillaGameData=false",
            "-Dforge.enableGameTest=true",
            "-Dneoforge.disableRenderPearlValidation=true",
            "-Dneoforge.some_thing=1",
            // Neither tunes the memory nor is one of the loaders'.
            "-Xss1M",
            "-Xmn128M",
            "-server",
            "-Xlog:gc",
            "--add-modules=jdk.incubator.vector",
            "--add-opens=java.base/java.lang=ALL-UNNAMED",
            "--add-exports=java.base/java.lang=ALL-UNNAMED",
            // Not known.
            "-XX:+SomethingNew",
            "-XX:+",
            "-XX:",
            "-xx:+UseG1GC",
            "-verbose:jni",
            "",
            "-",
        ];
        for option in refused {
            for spelling in [option.to_string(), format!("  {option}  ")] {
                assert!(!jvm_allowed(spelling.trim()), "{spelling:?}");
                assert_eq!(
                    allowed(std::slice::from_ref(&spelling)),
                    Vec::<String>::new(),
                    "{spelling:?}"
                );
            }
        }
    }

    #[test]
    fn the_usual_options_pass() {
        // Aikar's flags, without the memory.
        let aikar = "-XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200 \
            -XX:+UnlockExperimentalVMOptions -XX:+DisableExplicitGC -XX:+AlwaysPreTouch \
            -XX:G1NewSizePercent=30 -XX:G1MaxNewSizePercent=40 -XX:G1HeapRegionSize=8M \
            -XX:G1ReservePercent=20 -XX:G1HeapWastePercent=5 -XX:G1MixedGCCountTarget=4 \
            -XX:InitiatingHeapOccupancyPercent=15 -XX:G1MixedGCLiveThresholdPercent=90 \
            -XX:G1RSetUpdatingPauseTimePercent=5 -XX:SurvivorRatio=32 -XX:+PerfDisableSharedMem \
            -XX:MaxTenuringThreshold=1";
        // What the official launcher gives, and others that are often used.
        let others = "-XX:+UseZGC -XX:+ZGenerational -XX:-ZUncommit -XX:+UseShenandoahGC \
            -XX:ShenandoahGCMode=iu -XX:ShenandoahGCHeuristics=compact \
            -XX:ReservedCodeCacheSize=400M -XX:+UseStringDeduplication -XX:ConcGCThreads=2 \
            -Dfml.readTimeout=180 -Dfml.loginTimeout=1200 -Dforge.readTimeout=60 \
            -Dneoforge.readTimeout=60 -Dfml.earlyprogresswindow=false \
            -Dfml.disableScanTimeout=true -Dforge.logging.console.level=debug";
        for option in aikar.split_whitespace().chain(others.split_whitespace()) {
            assert!(jvm_allowed(option), "{option}");
        }
        assert_eq!(
            allowed(&[
                " -XX:+UseG1GC\n".to_string(),
                "-javaagent:a.jar".to_string(),
                "-Dfml.readTimeout=180".to_string(),
            ]),
            ["-XX:+UseG1GC", "-Dfml.readTimeout=180"]
        );
    }

    #[test]
    fn a_check_of_the_game_cannot_be_turned_off() {
        for name in [
            "ignoreInvalidMinecraftCertificates",
            "ignorePatchDiscrepancies",
        ] {
            for value in ["true", "false"] {
                let option = format!("-Dfml.{name}={value}");
                assert!(!jvm_allowed(&option), "{option}");
            }
        }
    }

    #[test]
    fn what_java_provides_of_its_own_is_left_to_the_friend() {
        for option in [
            "-XX:+UseJVMCICompiler",
            "-XX:+EagerJVMCI",
            "-XX:+UseJVMCINativeLibrary",
            "-XX:+UsePerfData",
            "-XX:-UsePerfData",
            "-XX:-PerfDisableSharedMem",
        ] {
            assert!(!jvm_allowed(option), "{option}");
        }
        assert!(jvm_allowed("-XX:+PerfDisableSharedMem"));
    }

    #[test]
    fn a_value_that_java_would_not_take_does_not_pass() {
        for option in [
            "-XX:G1HeapRegionSize=1k",
            "-XX:G1HeapRegionSize=1g",
            "-XX:ParallelGCThreads=0",
            "-XX:ParallelGCThreads=100000",
            "-XX:ConcGCThreads=0",
            "-XX:MaxTenuringThreshold=99",
            "-XX:G1NewSizePercent=101",
            "-XX:G1ReservePercent=90",
            "-XX:ReservedCodeCacheSize=999g",
            "-XX:ReservedCodeCacheSize=1m",
            "-XX:MaxMetaspaceSize=1m",
            "-XX:MaxGCPauseMillis=0",
            "-XX:MaxGCPauseMillis=1k",
            "-XX:SoftMaxHeapSize=999999999999t",
            "-XX:AllocatePrefetchStyle=9",
            "-XX:ShenandoahGCMode=fast",
            "-XX:ShenandoahGCHeuristics=abc",
            "-XX:ShenandoahGCMode=compact",
            "-Dfml.readTimeout=0",
            "-Dfml.readTimeout=999999",
            "-Dfml.earlyprogresswindow=maybe",
            "-Dforge.logging.console.level=loud",
        ] {
            assert!(!jvm_allowed(option), "{option}");
        }
        for option in [
            "-XX:NewSize=2097152",
            "-XX:MetaspaceSize=262144k",
            "-XX:G1HeapRegionSize=32M",
            "-XX:ReservedCodeCacheSize=1g",
            "-XX:NonNMethodCodeHeapSize=12M",
            "-XX:ProfiledCodeHeapSize=194M",
            "-XX:NonProfiledCodeHeapSize=194M",
            "-XX:MaxTenuringThreshold=15",
            "-XX:ShenandoahGCMode=generational",
            "-XX:ShenandoahGCHeuristics=adaptive",
        ] {
            assert!(jvm_allowed(option), "{option}");
        }
    }
}
