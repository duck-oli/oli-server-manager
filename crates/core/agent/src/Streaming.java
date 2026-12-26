import java.time.Duration;

import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingStream;

/**
 * Reads the events as they come. Compiled for Java 14, the first that can,
 * and loaded by its name, so that {@link NetAgent} also works where this does not.
 */
final class Streaming implements NetAgent.Source {
    private final RecordingStream stream = new RecordingStream();
    private final NetAgent.Sums sums = new NetAgent.Sums();
    private volatile boolean closed;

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
            stream.onError(ignored -> NetAgent.GAPS.incrementAndGet());
            // One that the stream starts itself would keep the server from ending.
            Thread thread = new Thread(this::read, "net-agent-events");
            thread.setDaemon(true);
            thread.start();
        } catch (Throwable failed) {
            stream.close();
            throw failed;
        }
    }

    /** In one thread, that of the stream. */
    private void count(RecordedEvent event) {
        sums.add(event);
        sums.take();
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
        return 2000;
    }

    @Override
    public void end() {
        stream.close();
    }
}
