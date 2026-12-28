//! Which of the options a manager recommends for Java reach a friend's game.
//!
//! Java has many ways to start a program, to load code and to write a file, and
//! more with every version. So what passes is listed, not what is refused: flags
//! that tune the memory and the collector, and a few properties. The memory
//! itself has a field of its own, which the friend may change, so `-Xmx` and
//! `-Xms` do not pass.

/// `-XX:+Name` and `-XX:-Name`.
const SWITCHES: &[&str] = &[
    "AlwaysActAsServerClassMachine",
    "AlwaysPreTouch",
    "CMSClassUnloadingEnabled",
    "CMSParallelRemarkEnabled",
    "ClassUnloading",
    "DisableExplicitGC",
    "DoEscapeAnalysis",
    "EagerJVMCI",
    "EliminateLocks",
    "ExitOnOutOfMemoryError",
    "ExplicitGCInvokesConcurrent",
    "G1UseAdaptiveIHOP",
    "IgnoreUnrecognizedVMOptions",
    "OmitStackTraceInFastThrow",
    "OptimizeStringConcat",
    "ParallelRefProcEnabled",
    "PerfDisableSharedMem",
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
    "UseJVMCICompiler",
    "UseJVMCINativeLibrary",
    "UseLargePages",
    "UseLoopPredicate",
    "UseNUMA",
    "UseNewLongCompare",
    "UseParNewGC",
    "UseParallelGC",
    "UseParallelOldGC",
    "UsePerfData",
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
/// `-XX:Name=` with a size.
const SIZES: &[&str] = &[
    "AllocatePrefetchStyle",
    "CMSInitiatingOccupancyFraction",
    "ConcGCThreads",
    "FreqInlineSize",
    "G1HeapRegionSize",
    "G1HeapWastePercent",
    "G1MaxNewSizePercent",
    "G1MixedGCCountTarget",
    "G1MixedGCLiveThresholdPercent",
    "G1NewSizePercent",
    "G1RSetUpdatingPauseTimePercent",
    "G1ReservePercent",
    "GCPauseIntervalMillis",
    "GCTimeRatio",
    "InitiatingHeapOccupancyPercent",
    "MaxDirectMemorySize",
    "MaxGCPauseMillis",
    "MaxHeapFreeRatio",
    "MaxInlineLevel",
    "MaxInlineSize",
    "MaxMetaspaceSize",
    "MaxNewSize",
    "MaxTenuringThreshold",
    "MetaspaceSize",
    "MinHeapFreeRatio",
    "NewRatio",
    "NewSize",
    "NmethodSweepActivity",
    "NonNMethodCodeHeapSize",
    "NonProfiledCodeHeapSize",
    "ParallelGCThreads",
    "ProfiledCodeHeapSize",
    "ReservedCodeCacheSize",
    "SoftMaxHeapSize",
    "SoftRefLRUPolicyMSPerMB",
    "SurvivorRatio",
    "TargetSurvivorRatio",
    "ThreadPriorityPolicy",
    "ZAllocationSpikeTolerance",
    "ZCollectionInterval",
    "ZUncommitDelay",
];
/// `-XX:Name=` with a word of small letters.
const WORDS: &[&str] = &["ShenandoahGCHeuristics", "ShenandoahGCMode"];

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
    // The young generation and the stack of a thread.
    if let Some(size) = option
        .strip_prefix("-Xmn")
        .or_else(|| option.strip_prefix("-Xss"))
    {
        return is_size(size);
    }
    matches!(option, "-server" | "--add-modules=jdk.incubator.vector")
}

fn is_allowed_flag(flag: &str) -> bool {
    if let Some(name) = flag.strip_prefix(['+', '-']) {
        return SWITCHES.contains(&name);
    }
    flag.split_once('=').is_some_and(|(name, value)| {
        if WORDS.contains(&name) {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase())
        } else {
            SIZES.contains(&name) && is_size(value)
        }
    })
}

fn is_allowed_property(name: &str, value: &str) -> bool {
    let is_word = |longest: usize| {
        (1..=longest).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    };
    let is_truth = matches!(value, "true" | "false");
    match name {
        "file.encoding" => is_word(32),
        "user.language" | "user.country" => is_word(8),
        "java.net.preferIPv4Stack"
        | "fml.ignoreInvalidMinecraftCertificates"
        | "fml.ignorePatchDiscrepancies" => is_truth,
        "fml.readTimeout" => is_size(value),
        // Only the value that closes a hole.
        "log4j2.formatMsgNoLookups" | "aikars.new.flags" => value == "true",
        "using.aikars.flags" => value == "https://mcflags.emc.gg",
        _ => false,
    }
}

/// Digits, with the letter of a unit or none.
fn is_size(value: &str) -> bool {
    let digits = value
        .strip_suffix(['k', 'K', 'm', 'M', 'g', 'G', 't', 'T'])
        .unwrap_or(value);
    (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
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
            -XX:MaxTenuringThreshold=1 -Dusing.aikars.flags=https://mcflags.emc.gg \
            -Daikars.new.flags=true";
        // What the official launcher gives, and others that are often used.
        let others = "-XX:+UseZGC -XX:+ZGenerational -XX:-ZUncommit -XX:+UseShenandoahGC \
            -XX:ShenandoahGCMode=iu -XX:ShenandoahGCHeuristics=compact -Xmn128M -Xss1m \
            -XX:ReservedCodeCacheSize=400M -XX:+UseStringDeduplication -XX:ConcGCThreads=2 \
            --add-modules=jdk.incubator.vector -Dfile.encoding=UTF-8 -Duser.language=en \
            -Duser.country=US -Djava.net.preferIPv4Stack=true \
            -Dlog4j2.formatMsgNoLookups=true -Dfml.readTimeout=180 \
            -Dfml.ignoreInvalidMinecraftCertificates=true -Dfml.ignorePatchDiscrepancies=true";
        for option in aikar.split_whitespace().chain(others.split_whitespace()) {
            assert!(jvm_allowed(option), "{option}");
        }
        assert_eq!(
            allowed(&[
                " -XX:+UseG1GC\n".to_string(),
                "-javaagent:a.jar".to_string(),
                "-Xss1M".to_string(),
            ]),
            ["-XX:+UseG1GC", "-Xss1M"]
        );
    }
}
