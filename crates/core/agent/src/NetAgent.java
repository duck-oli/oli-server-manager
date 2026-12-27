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

import jdk.jfr.FlightRecorder;
import jdk.jfr.Recording;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

/**
 * Counts what a Minecraft server sends and receives, and tells it to the server
 * manager that started the server.
 *
 * <p>The bytes come from the flight recorder of Java, which notes each read and
 * write of a socket. Every second, or ten in an old Java, the sums since the
 * start go to 127.0.0.1 in one packet: {@code <token> <sent> <received>}. Once some
 * were or may have been lost, {@code partial} follows, with how often that was. If
 * nothing can be told it is {@code <token> unsupported} and why: {@code java},
 * {@code options} or {@code failed}, which can pass. Nothing else is read, and nothing
 * is received.
 *
 * <p>The server comes first: whatever fails here ends in here, prints nothing and
 * leaves the server alone. For that no method of this class itself may name a class
 * of the recorder in its parameters: Java would refuse to start where there is none.
 *
 * <p>Its argument is {@code <port>,<token>,<folder>}, where the folder is there and
 * takes all files of the recorder: there are no others anywhere. It has to be all
 * ASCII, for which it may start from the server's own: Java garbles anything else
 * here, and the recorder would write nothing without saying so. Without an argument
 * the agent does nothing, which shows that a Java starts with it.
 */
public final class NetAgent implements Runnable {
    static final String READ = "jdk.SocketRead";
    static final String WRITE = "jdk.SocketWrite";
    /** Comes every second, which shows that the recorder does record. */
    static final String BEAT = "jdk.CPULoad";
    /** Says that events were thrown away, as when there are too many at once. */
    static final String LOSS = "jdk.DataLoss";
    static final Duration BEAT_INTERVAL = Duration.ofSeconds(1);

    /** How old the last beat may be for the sums to be told. */
    private static final long FRESH_NS = 8_000_000_000L;
    /** After how long without one a recording is given up. Java may have paused. */
    private static final long DEAD_NS = 60_000_000_000L;
    /** Java ends the whole server if the recorder finds the disk full. */
    private static final long LEAST_ROOM = 512L * 1024 * 1024;
    /** The smallest there is, so that the files stay small. */
    private static final long CHUNK_BYTES = 1024 * 1024;
    /** How often in a row a recording that broke off is begun again. */
    private static final int MAX_STARTS = 5;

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
        this.folder = Paths.get(parts[2]);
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
            String problem = "failed";
            try {
                problem = problem();
                if (problem == null) {
                    problem = "failed";
                    measure(socket);
                }
            } finally {
                // Whether it has never worked or does no more.
                send(socket, "unsupported " + problem);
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

    /** Counts until that breaks off for good. */
    private void measure(DatagramSocket socket) {
        Source source = null;
        int starts = 0;
        long begun = 0;
        boolean isFirst = true;
        boolean isKept = false;
        while (true) {
            boolean hasRoom = folder.toFile().getUsableSpace() >= LEAST_ROOM;
            if (source != null && !(hasRoom && source.goesOn() && !isDead(begun))) {
                source.end();
                source = null;
                // Only a recording that broke off by itself counts.
                starts = hasRoom ? starts : 0;
            }
            if (source == null && hasRoom) {
                // One that never worked will not the next time.
                if (starts == MAX_STARTS || (starts > 0 && !beats)) {
                    return;
                }
                starts++;
                if (!isFirst) {
                    // What came before it is not counted.
                    Totals.add(0, 0, true);
                }
                begun = System.nanoTime();
                source = begin();
                if (source == null) {
                    return;
                }
            }
            isFirst = false;
            if (source == null) {
                trySend(socket, "unsupported failed");
            } else if (hasBeat(begun) && System.nanoTime() - lastBeat < FRESH_NS) {
                if (!isKept && !Recorder.isInFolder()) {
                    source.end();
                    return;
                }
                isKept = true;
                starts = 0;
                trySend(socket, Totals.told());
            }
            if (source == null) {
                pause(2000);
            } else {
                source.await();
            }
        }
    }

    private void trySend(DatagramSocket socket, String what) {
        try {
            send(socket, what);
        } catch (IOException ignored) {
            // The next one tells it all.
        }
    }

    static void pause(long millis) {
        long end = System.nanoTime() + millis * 1_000_000;
        for (long left; (left = end - System.nanoTime()) > 0; ) {
            try {
                Thread.sleep(left / 1_000_000 + 1);
            } catch (InterruptedException ignored) {
                // Meant for someone else.
            }
        }
    }

    /** Whether the recording begun then has shown that it records. */
    private static boolean hasBeat(long begun) {
        return beats && lastBeat - begun > 0;
    }

    private static boolean isDead(long begun) {
        return System.nanoTime() - (hasBeat(begun) ? lastBeat : begun) > DEAD_NS;
    }

    /**
     * Why nothing can be counted, {@code null} if it can. A recording of the user's is
     * in the way: settings are common to all, and theirs would fill with every packet.
     * So are settings of their own, as they may say where the files go.
     */
    private String problem() {
        try {
            Class.forName("jdk.jfr.FlightRecorder");
        } catch (Throwable missing) {
            return "java";
        }
        try {
            // Theirs may begin only after this.
            for (String option : ManagementFactory.getRuntimeMXBean().getInputArguments()) {
                if (option.startsWith("-XX:StartFlightRecording")
                        || option.startsWith("-XX:FlightRecorderOptions")) {
                    return "options";
                }
            }
            if (!Recorder.isAvailable()) {
                return "java";
            }
            if (Recorder.isTaken()) {
                return "options";
            }
            Recorder.keepIn(folder, instrumentation);
            return null;
        } catch (Throwable ignored) {
            return "failed";
        }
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
        /** Called again and again. {@code false} if no more is counted. */
        boolean goesOn();

        /** After how many milliseconds it is to be called again. */
        long interval();

        /** Returns when it is to be called again. */
        default void await() {
            pause(interval());
        }

        void end();
    }

    /** What to do with the recorder. */
    static final class Recorder {
        private static final String PACKAGE = "jdk.jfr.internal";

        static boolean isAvailable() {
            return FlightRecorder.isAvailable();
        }

        static boolean isTaken() {
            return FlightRecorder.isInitialized()
                    && !FlightRecorder.getFlightRecorder().getRecordings().isEmpty();
        }

        /** Where the recorder keeps its files. */
        private static Path own;

        /**
         * Has the recorder keep small files in {@code folder}. Java has no proper way
         * to choose that at run time without starting much that is the server's to
         * start, its logging among it. Fails if this one is gone, before anything is
         * written elsewhere.
         */
        static void keepIn(Path folder, Instrumentation instrumentation) throws Exception {
            Class<?> type = Class.forName(PACKAGE + ".Repository");
            open(type, instrumentation);
            Object repository = invoke(type.getDeclaredMethod("getRepository"), null);
            Class<?> pathType = null;
            for (Method method : type.getDeclaredMethods()) {
                if (method.getName().equals("setBasePath")) {
                    pathType = method.getParameterTypes()[0];
                    invoke(method, repository, as(pathType, folder));
                }
            }
            // It would go by the full path of a folder with a name of its own, which
            // need not be all ASCII. That one is made and named here in its place.
            own = Files.createDirectory(folder.resolve("recorder"));
            Object wrapped = as(pathType, own);
            chosen().set(repository, wrapped);
            if (!own.toString().equals(place())) {
                throw new IOException("not kept");
            }
            try {
                Class<?> options = Class.forName(PACKAGE + ".Options");
                invoke(options.getDeclaredMethod("setMaxChunkSize", long.class), null, CHUNK_BYTES);
            } catch (Throwable ignored) {
                // They are larger.
            }
            try {
                // Removed when the server ends in order, as far as nothing is open.
                Field cleaned = type.getDeclaredField("cleanupDirectories");
                cleaned.setAccessible(true);
                @SuppressWarnings("unchecked")
                Collection<Object> folders = (Collection<Object>) cleaned.get(repository);
                folders.add(wrapped);
            } catch (Throwable ignored) {
                // The manager removes it at the next start.
            }
        }

        private static Field chosen() throws Exception {
            Field chosen = Class.forName(PACKAGE + ".Repository").getDeclaredField("repository");
            chosen.setAccessible(true);
            return chosen;
        }

        /** Where the recorder says its files go. */
        private static String place() throws Exception {
            Class<?> type = Class.forName(PACKAGE + ".Repository");
            Object repository = invoke(type.getDeclaredMethod("getRepository"), null);
            return String.valueOf(chosen().get(repository));
        }

        /** Whether the files of a recording that runs are where they are to be. */
        static boolean isInFolder() {
            String[] files = own.toFile().list((folder, name) -> name.endsWith(".jfr"));
            try {
                return own.toString().equals(place()) && files != null && files.length > 0;
            } catch (Exception gone) {
                return false;
            }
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
     * What there was since the start. All of it changes and is read at once, so that no
     * sums are told without the gaps in them.
     */
    static final class Totals {
        private static long sent;
        private static long received;
        /** How often bytes were or may have been lost. */
        private static long gaps;

        private Totals() { }

        /** Adds what was counted, and whether something is missing in or before it. */
        static synchronized void add(long moreSent, long moreReceived, boolean isGap) {
            sent += moreSent;
            received += moreReceived;
            if (isGap) {
                gaps++;
            }
        }

        /** As it goes into the packet. */
        static synchronized String told() {
            return sent + " " + received + (gaps > 0 ? " partial " + gaps : "");
        }
    }

    /** What some events say, before it counts. For one thread. */
    static final class Sums {
        private long sent;
        private long received;
        private boolean beat;
        private boolean loss;

        /** Adds an event. Its bytes are negative at the end of a stream. */
        void add(RecordedEvent event) {
            String name = event.getEventType().getName();
            if (name.equals(READ)) {
                received += Math.max(0, event.getLong("bytesRead"));
            } else if (name.equals(WRITE)) {
                sent += Math.max(0, event.getLong("bytesWritten"));
            } else if (name.equals(BEAT)) {
                beat = true;
            } else if (name.equals(LOSS)) {
                lose();
            }
        }

        /** Something is missing in what was added, or will be. */
        void lose() {
            loss = true;
        }

        /** Lets it count and begins anew. */
        void take() {
            if (sent > 0 || received > 0 || loss) {
                Totals.add(sent, received, loss);
            }
            if (beat) {
                lastBeat = System.nanoTime();
                beats = true;
            }
            sent = 0;
            received = 0;
            beat = false;
            loss = false;
        }
    }

    /**
     * For Java that cannot stream events: one recording after the other, each
     * written to a file and read when it has ended.
     */
    static final class Polling implements Source {
        /** How far the times of events may be off. */
        private static final long MARGIN_MS = 20;

        private Recording recording = record();
        /** What ended before is in the recording before this one. */
        private Instant from = Instant.MIN;

        private static Recording record() {
            Recording recording = new Recording();
            try {
                recording.enable(READ).withThreshold(Duration.ZERO).withoutStackTrace();
                recording.enable(WRITE).withThreshold(Duration.ZERO).withoutStackTrace();
                recording.enable(BEAT).withPeriod(BEAT_INTERVAL);
                recording.enable(LOSS);
                recording.start();
                return recording;
            } catch (Throwable failed) {
                recording.close();
                throw failed;
            }
        }

        /**
         * Each recording brings much that is written for it alone, so they are long,
         * but for the first, which tells whether this works.
         */
        @Override
        public long interval() {
            return beats ? 10_000 : 2000;
        }

        /** Whether it works shows in the beats. */
        @Override
        public boolean goesOn() {
            Recording old = recording;
            try {
                // Both run for a moment, so that nothing is missed. What happens then
                // is in both, and belongs to the one its end is in.
                recording = record();
                pause(MARGIN_MS);
                Instant until = Instant.now();
                pause(MARGIN_MS);
                old.stop();
                // All of it or nothing.
                Sums sums = read(old, from, until);
                from = until;
                sums.take();
            } catch (Throwable ignored) {
                if (old != recording) {
                    // What only the old one had is lost.
                    Totals.add(0, 0, true);
                }
            } finally {
                if (old != recording) {
                    old.close();
                }
            }
            return true;
        }

        private static Sums read(Recording recording, Instant from, Instant until)
                throws IOException {
            Sums sums = new Sums();
            // Beside the recorder's files, so that it goes with them.
            Path file = Recorder.own.resolve("net-agent.dump");
            try {
                recording.dump(file);
                if (Files.size(file) == 0) {
                    // Java would not close such a file again.
                    throw new IOException("nothing was recorded");
                }
                try (RecordingFile events = new RecordingFile(file)) {
                    while (events.hasMoreEvents()) {
                        RecordedEvent event = events.readEvent();
                        Instant end = event.getEndTime();
                        if (!end.isBefore(from) && end.isBefore(until)) {
                            sums.add(event);
                        }
                    }
                }
                return sums;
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
