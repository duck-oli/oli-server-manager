import java.io.File;
import java.io.IOException;
import java.lang.instrument.Instrumentation;
import java.lang.management.ManagementFactory;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Duration;
import java.time.Instant;
import java.util.Collection;
import java.util.Collections;
import java.util.concurrent.atomic.AtomicLong;

import jdk.jfr.FlightRecorder;
import jdk.jfr.Recording;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

/**
 * Counts what a Minecraft server sends and receives, and tells it to the server
 * manager that started the server.
 *
 * <p>The bytes come from the flight recorder of Java, which notes each read and
 * write of a socket. Every two seconds the sums since the start go to 127.0.0.1 in
 * one packet: {@code <token> <sent> <received>}, or {@code <token> unsupported} if
 * they cannot be told here. Nothing else is read, and nothing is received.
 *
 * <p>The server comes first: whatever fails here ends in here, prints nothing and
 * leaves the server alone. For that no method of this class itself may name a class
 * of the recorder in its parameters: Java would refuse to start where there is none.
 *
 * <p>Its argument is {@code <port>,<token>,<folder>}, where the folder is for the
 * files of the recorder, as the hexadecimal digits of its name in UTF-8: Java garbles
 * all but ASCII here. Without an argument it does nothing, which shows that a Java
 * starts with it.
 */
public final class NetAgent implements Runnable {
    static final String READ = "jdk.SocketRead";
    static final String WRITE = "jdk.SocketWrite";
    /** Comes every second, which shows that the recorder does record. */
    static final String BEAT = "jdk.CPULoad";
    static final Duration BEAT_INTERVAL = Duration.ofSeconds(1);

    private static final long INTERVAL_MS = 2000;
    /** How long there may be no beat. */
    private static final long SILENCE_NS = 8_000_000_000L;
    /** How long the first one may take, while the server starts. */
    private static final long FIRST_NS = 60_000_000_000L;
    /** Java ends the whole server if the recorder finds the disk full. */
    private static final long LEAST_ROOM = 512L * 1024 * 1024;
    /** The smallest there is, so that the files stay small. */
    private static final long CHUNK_BYTES = 1024 * 1024;
    /** How often a recording that broke off is begun again. */
    private static final int MAX_STARTS = 5;

    private static final AtomicLong SENT = new AtomicLong();
    private static final AtomicLong RECEIVED = new AtomicLong();
    private static volatile boolean beats;
    private static volatile long lastBeat;

    private final int port;
    private final String token;
    private final Path folder;
    private final Instrumentation instrumentation;

    private NetAgent(String argument, Instrumentation instrumentation) {
        String[] parts = argument.split(",", 3);
        this.port = Integer.parseInt(parts[0]);
        this.token = parts[1];
        byte[] name = new byte[parts[2].length() / 2];
        for (int i = 0; i < name.length; i++) {
            name[i] = (byte) Integer.parseInt(parts[2].substring(2 * i, 2 * i + 2), 16);
        }
        this.folder = Paths.get(new String(name, StandardCharsets.UTF_8));
        this.instrumentation = instrumentation;
    }

    public static void premain(String argument, Instrumentation instrumentation) {
        try {
            leaveClassPath();
            if (argument == null || argument.isEmpty()) {
                return;
            }
            Thread thread = new Thread(new NetAgent(argument, instrumentation), "net-agent");
            thread.setDaemon(true);
            thread.start();
        } catch (Throwable ignored) {
            // The server starts all the same.
        }
    }

    /**
     * Java 8 adds an agent to {@code java.class.path}, where some mod loaders look
     * for what to load. The server is to see what it would without this.
     */
    private static void leaveClassPath() {
        String path = System.getProperty("java.class.path");
        int last = path == null ? -1 : path.lastIndexOf(File.pathSeparatorChar);
        if (last >= 0) {
            String name = new File(path.substring(last + 1)).getName();
            if (name.startsWith("net-agent-") && name.endsWith(".jar")) {
                System.setProperty("java.class.path", path.substring(0, last));
            }
        }
    }

    @Override
    public void run() {
        try (DatagramSocket socket = new DatagramSocket(new InetSocketAddress(local(), 0))) {
            if (!(isUsable() && measure(socket))) {
                send(socket, "unsupported");
            }
        } catch (Throwable ignored) {
            // The manager hears nothing more, and shows that.
        }
    }

    private static InetAddress local() throws IOException {
        return InetAddress.getByAddress(new byte[] {127, 0, 0, 1});
    }

    private void send(DatagramSocket socket, String what) throws IOException {
        byte[] bytes = (token + " " + what).getBytes(StandardCharsets.US_ASCII);
        socket.send(new DatagramPacket(bytes, bytes.length, local(), port));
    }

    /** Counts until that breaks off. {@code false} if it has never worked. */
    private boolean measure(DatagramSocket socket) {
        Source source = null;
        int starts = 0;
        while (true) {
            boolean hasRoom = room() >= LEAST_ROOM;
            if (source != null && !(hasRoom && source.goesOn() && isAlive())) {
                source.end();
                source = null;
                // Only a recording that broke off by itself counts.
                starts -= hasRoom ? 0 : 1;
            }
            if (source == null && hasRoom) {
                // One that never worked will not the next time.
                if (starts == MAX_STARTS || (starts > 0 && !beats)) {
                    return beats;
                }
                starts++;
                lastBeat = System.nanoTime();
                source = begin();
                if (source == null) {
                    return beats;
                }
            }
            if (source != null && beats && isAlive()) {
                try {
                    send(socket, SENT.get() + " " + RECEIVED.get());
                } catch (IOException ignored) {
                    // The next one tells it all.
                }
            }
            try {
                Thread.sleep(INTERVAL_MS);
            } catch (InterruptedException ignored) {
                // Meant for someone else.
            }
        }
    }

    /** Whether the recorder records, or may still begin to. */
    private static boolean isAlive() {
        return System.nanoTime() - lastBeat < (beats ? SILENCE_NS : FIRST_NS);
    }

    /**
     * Whether there is a recorder that is not the user's. Settings are common to all
     * recordings: with one of ours, theirs would fill with every packet.
     */
    private boolean isUsable() {
        try {
            Class.forName("jdk.jfr.FlightRecorder");
            boolean isSetUp = false;
            // Theirs may begin only after this.
            for (String option : ManagementFactory.getRuntimeMXBean().getInputArguments()) {
                if (option.startsWith("-XX:StartFlightRecording")) {
                    return false;
                }
                isSetUp |= option.startsWith("-XX:FlightRecorderOptions");
            }
            return Recorder.isFree() && (isSetUp || Recorder.setUp(folder, instrumentation));
        } catch (Throwable ignored) {
            return false;
        }
    }

    /** The room there is where the recorder may write. */
    private long room() {
        File usual = new File(System.getProperty("java.io.tmpdir"));
        return Math.min(folder.toFile().getUsableSpace(), usual.getUsableSpace());
    }

    /** Begins to count the best way this Java knows, {@code null} if there is none. */
    private static Source begin() {
        try {
            // Not for Java before 14, which cannot even load it.
            return (Source) Class.forName("Streaming").getDeclaredConstructor().newInstance();
        } catch (Throwable ignored) {
            // The other way does with less.
        }
        try {
            return new Polling();
        } catch (Throwable ignored) {
            return null;
        }
    }

    /** What feeds the sums. */
    interface Source {
        /** Called every two seconds. {@code false} if no more is counted. */
        boolean goesOn();

        void end();
    }

    /** What to do with the recorder. */
    static final class Recorder {
        private static final String PACKAGE = "jdk.jfr.internal";

        static boolean isFree() {
            return FlightRecorder.isAvailable()
                    && (!FlightRecorder.isInitialized()
                            || FlightRecorder.getFlightRecorder().getRecordings().isEmpty());
        }

        /** Adds what an event says. The bytes are negative at the end of a stream. */
        static void count(RecordedEvent event) {
            String name = event.getEventType().getName();
            if (name.equals(READ)) {
                RECEIVED.addAndGet(Math.max(0, event.getLong("bytesRead")));
            } else if (name.equals(WRITE)) {
                SENT.addAndGet(Math.max(0, event.getLong("bytesWritten")));
            } else if (name.equals(BEAT)) {
                lastBeat = System.nanoTime();
                beats = true;
            }
        }

        /**
         * Has the recorder keep small files in {@code folder}. Java has no proper way
         * to choose that at run time without starting much that is the server's to
         * start, its logging among it. If this one is gone, they are in the temporary
         * folder. {@code false} if the recorder cannot write to the folder.
         */
        static boolean setUp(Path folder, Instrumentation instrumentation) {
            Path reachable = reachable(folder);
            if (reachable == null) {
                return false;
            }
            try {
                open(Class.forName(PACKAGE + ".Repository"), instrumentation);
                Class<?> options = Class.forName(PACKAGE + ".Options");
                invoke(options.getDeclaredMethod("setMaxChunkSize", long.class), null, CHUNK_BYTES);
            } catch (Throwable ignored) {
                // They are larger.
            }
            try {
                keepIn(reachable);
            } catch (Throwable ignored) {
                // See above.
            }
            return true;
        }

        /**
         * The recorder records nothing, and does not say so, if the name of its folder
         * is not all ASCII. What is above the server's own folder can be left out.
         */
        private static Path reachable(Path folder) {
            if (isAscii(folder)) {
                return folder;
            }
            try {
                Path relative = Paths.get("").toAbsolutePath().relativize(folder);
                return isAscii(relative) ? relative : null;
            } catch (IllegalArgumentException otherDrive) {
                return null;
            }
        }

        private static boolean isAscii(Path path) {
            return path.toString().chars().allMatch(c -> c < 128);
        }

        private static void keepIn(Path folder) throws Exception {
            Class<?> type = Class.forName(PACKAGE + ".Repository");
            Object repository = invoke(type.getDeclaredMethod("getRepository"), null);
            Class<?> pathType = null;
            for (Method method : type.getDeclaredMethods()) {
                if (method.getName().equals("setBasePath")) {
                    pathType = method.getParameterTypes()[0];
                    invoke(method, repository, as(pathType, folder));
                }
            }
            // It has found a name with the number of this process, and would go by the
            // full path of that. The folder is made and named here in its place.
            Field chosen = type.getDeclaredField("repository");
            chosen.setAccessible(true);
            Path name = Paths.get(chosen.get(repository).toString()).getFileName();
            Path own = Files.createDirectories(folder.resolve(name));
            Object wrapped = as(pathType, own);
            chosen.set(repository, wrapped);
            Polling.folder = own;
            // Removed when the server ends in order, as far as nothing is open.
            Field cleaned = type.getDeclaredField("cleanupDirectories");
            cleaned.setAccessible(true);
            @SuppressWarnings("unchecked")
            Collection<Object> folders = (Collection<Object>) cleaned.get(repository);
            folders.add(wrapped);
        }

        private static Object invoke(Method method, Object of, Object... arguments)
                throws Exception {
            method.setAccessible(true);
            return method.invoke(of, arguments);
        }

        /** Some versions wrap a path in a class of their own. */
        private static Object as(Class<?> type, Path path) throws Exception {
            if (type == Path.class) {
                return path;
            }
            Constructor<?> wrap = type.getDeclaredConstructor(String.class);
            wrap.setAccessible(true);
            return wrap.newInstance(path.toString());
        }

        /** Opens the package of a class to this one. Java 8 has nothing to open. */
        private static void open(Class<?> of, Instrumentation instrumentation) throws Exception {
            Method moduleOf;
            try {
                moduleOf = Class.class.getMethod("getModule");
            } catch (NoSuchMethodException old) {
                return;
            }
            Class<?> module = Class.forName("java.lang.Module");
            Class<?> set = java.util.Set.class;
            Class<?> map = java.util.Map.class;
            Object opens = Collections.singletonMap(PACKAGE,
                    Collections.singleton(moduleOf.invoke(NetAgent.class)));
            Instrumentation.class
                    .getMethod("redefineModule", module, set, map, map, set, map)
                    .invoke(instrumentation, moduleOf.invoke(of), Collections.emptySet(),
                            Collections.emptyMap(), opens, Collections.emptySet(),
                            Collections.emptyMap());
        }
    }

    /**
     * For Java that cannot stream events: one recording after the other, each
     * written to a file and read when it has ended.
     */
    static final class Polling implements Source {
        /** How far the times of events may be off. */
        private static final long MARGIN_MS = 20;
        /** Where the recorder's own files are, if that is known. */
        static volatile Path folder;

        private Recording recording = record();
        /** What ended before is in the recording before this one. */
        private Instant from = Instant.MIN;

        private static Recording record() {
            Recording recording = new Recording();
            recording.enable(READ).withThreshold(Duration.ZERO).withoutStackTrace();
            recording.enable(WRITE).withThreshold(Duration.ZERO).withoutStackTrace();
            recording.enable(BEAT).withPeriod(BEAT_INTERVAL);
            recording.start();
            return recording;
        }

        /** Whether it works shows in the beats. */
        @Override
        public boolean goesOn() {
            Recording old = recording;
            try {
                // Both run for a moment, so that nothing is missed. What happens then
                // is in both, and belongs to the one its end is in.
                recording = record();
                Thread.sleep(MARGIN_MS);
                Instant until = Instant.now();
                Thread.sleep(MARGIN_MS);
                old.stop();
                read(old, from, until);
                from = until;
            } catch (Throwable ignored) {
                // What the recording had is lost, or still to come.
            } finally {
                if (old != recording) {
                    old.close();
                }
            }
            return true;
        }

        private static void read(Recording recording, Instant from, Instant until)
                throws IOException {
            // Beside the recorder's files, so that it goes with them.
            Path file = folder == null
                    ? Files.createTempFile("net-agent", ".jfr")
                    : folder.resolve("net-agent.jfr");
            try {
                recording.dump(file);
                if (Files.size(file) == 0) {
                    // Nothing was recorded. Java would not close such a file again.
                    return;
                }
                try (RecordingFile events = new RecordingFile(file)) {
                    while (events.hasMoreEvents()) {
                        RecordedEvent event = events.readEvent();
                        Instant end = event.getEndTime();
                        if (!end.isBefore(from) && end.isBefore(until)) {
                            Recorder.count(event);
                        }
                    }
                }
            } finally {
                Files.deleteIfExists(file);
            }
        }

        @Override
        public void end() {
            recording.close();
        }
    }
}
