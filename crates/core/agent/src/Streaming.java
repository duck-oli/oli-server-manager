import java.time.Duration;

import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingStream;

/**
 * Reads the events as they come. Compiled for Java 14, the first that can,
 * and loaded by its name, so that {@link NetAgent} also works where this does not.
 */
final class Streaming implements NetAgent.Source {
    private static final long SETTLE_MS = 100;

    private final RecordingStream stream = new RecordingStream();
    private final NetAgent.Sums sums = new NetAgent.Sums();
    private volatile boolean closed;
    /** Set and read with the lock of this. */
    private boolean ended;
    /** How often something was taken, and how often when it was last waited for. */
    private long taken;
    private long awaited;

    Streaming() {
        try {
            for (String name : new String[] {NetAgent.READ, NetAgent.WRITE}) {
                stream.enable(name)
                        .withThreshold(Duration.ZERO)
                        .withoutStackTrace()
                        // Newer versions leave out most of them otherwise.
                        .with("throttle", "off");
                stream.onEvent(name, this::count);
            }
            stream.enable(NetAgent.BEAT).withPeriod(NetAgent.BEAT_INTERVAL);
            stream.onEvent(NetAgent.BEAT, this::count);
            stream.enable(NetAgent.LOSS);
            stream.onEvent(NetAgent.LOSS, this::count);
            stream.setReuse(true);
            stream.setOrdered(false);
            stream.setMaxAge(Duration.ofSeconds(5));
            // Else it prints them. Something was not read then.
            stream.onError(ignored -> sums.lose());
            // That something was lost can come after other events of the same second.
            stream.onFlush(this::take);
            // One that the stream starts itself would keep the server from ending.
            Thread thread = new Thread(this::read, "net-agent-events");
            thread.setDaemon(true);
            thread.start();
        } catch (Throwable failed) {
            stream.close();
            throw failed;
        }
    }

    /** This and what follows happen in one thread, that of the stream. */
    private void count(RecordedEvent event) {
        sums.add(event);
    }

    private synchronized void take() {
        // What comes later belongs to the gap that the next recording begins with.
        if (!ended) {
            sums.take();
            taken++;
            notifyAll();
        }
    }

    private void read() {
        try {
            stream.start();
        } catch (Throwable ignored) {
            // Shows in that no more comes.
        } finally {
            closed = true;
        }
    }

    @Override
    public boolean goesOn() {
        return !closed;
    }

    @Override
    public long interval() {
        return 1000;
    }

    /**
     * Until something was taken, which the stream does about once a second. With a
     * clock of its own this would now and then tell the same sums twice and then two
     * seconds at once, which reads as none and then twice as much. If nothing comes
     * it returns all the same, later.
     */
    @Override
    public void await() {
        synchronized (this) {
            long end = System.nanoTime() + 2 * interval() * 1_000_000;
            for (long left; taken == awaited && (left = end - System.nanoTime()) > 0; ) {
                try {
                    wait(left / 1_000_000 + 1);
                } catch (InterruptedException ignored) {
                    // Meant for someone else.
                }
            }
        }
        // It takes twice within a moment: both go into one telling.
        NetAgent.pause(SETTLE_MS);
        synchronized (this) {
            awaited = taken;
        }
    }

    @Override
    public void end() {
        synchronized (this) {
            ended = true;
        }
        stream.close();
    }
}
