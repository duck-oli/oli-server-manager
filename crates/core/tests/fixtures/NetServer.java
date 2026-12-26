import java.io.BufferedReader;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.nio.file.Files;

/**
 * Stands in for a Minecraft server in the tests that measure with a real Java. It
 * has the console of one, and two ports on 127.0.0.1, which it prints. The first is
 * served the way Netty does it, the second the way older programs do.
 *
 * <p>Who connects sends two numbers of four bytes: how many bytes follow, and how
 * many are wanted back, which come 200 at a time.
 */
public final class NetServer {
    private static final int PACKET = 200;

    /** Some servers name a class of their own for this, which works only at first. */
    public static final class Logs extends java.util.logging.LogManager { }

    /** Longer than any test takes. */
    private static final long LIFETIME_MS = 300_000;

    public static void main(String[] arguments) throws Exception {
        Thread guard = new Thread(NetServer::endWithTheTest);
        guard.setDaemon(true);
        guard.start();
        System.setProperty("java.util.logging.manager", Logs.class.getName());
        System.out.println("logs " + java.util.logging.LogManager.getLogManager().getClass());
        InetAddress here = InetAddress.getByName("127.0.0.1");
        ServerSocketChannel channels = ServerSocketChannel.open();
        channels.bind(new InetSocketAddress(here, 0));
        ServerSocket sockets = new ServerSocket(0, 5, here);
        serve(() -> channel(channels.accept()));
        serve(() -> socket(sockets.accept()));
        System.out.println("class path " + System.getProperty("java.class.path"));
        System.out.println("ports " + channels.socket().getLocalPort() + " "
                + sockets.getLocalPort());
        System.out.println("[12:00:00] [Server thread/INFO]: Done (0.1s)! For help, type \"help\"");

        BufferedReader console = new BufferedReader(new InputStreamReader(System.in));
        for (String line; (line = console.readLine()) != null; ) {
            if (line.equals("stop")) {
                System.exit(0);
            } else if (line.equals("return")) {
                // Only daemons are left now.
                return;
            } else if (line.startsWith("file ")) {
                file(Integer.parseInt(line.substring(5)));
                System.out.println("file done");
            }
        }
    }

    /** Ends this when the test says so, or if there is no test to say it any more. */
    private static void endWithTheTest() {
        long end = System.nanoTime() + LIFETIME_MS * 1_000_000;
        while (!new File("end-of-test").exists() && System.nanoTime() < end) {
            try {
                Thread.sleep(50);
            } catch (InterruptedException ignored) {
                // It goes on.
            }
        }
        Runtime.getRuntime().halt(99);
    }

    private interface Work {
        void run() throws IOException;
    }

    private static void serve(Work work) {
        Thread thread = new Thread(() -> {
            while (true) {
                try {
                    work.run();
                } catch (IOException error) {
                    System.out.println(error);
                }
            }
        });
        thread.setDaemon(true);
        thread.start();
    }

    private static void channel(SocketChannel channel) throws IOException {
        try (SocketChannel client = channel) {
            ByteBuffer buffer = ByteBuffer.allocateDirect(64 * 1024);
            buffer.limit(8);
            while (buffer.hasRemaining()) {
                client.read(buffer);
            }
            buffer.flip();
            int in = buffer.getInt();
            int out = buffer.getInt();
            while (in > 0) {
                buffer.clear();
                in -= client.read(buffer);
            }
            for (; out > 0; out -= PACKET) {
                buffer.clear();
                buffer.limit(PACKET);
                while (buffer.hasRemaining()) {
                    client.write(buffer);
                }
            }
        }
    }

    private static void socket(Socket socket) throws IOException {
        try (Socket client = socket) {
            InputStream input = client.getInputStream();
            OutputStream output = client.getOutputStream();
            byte[] buffer = new byte[64 * 1024];
            int have = 0;
            while (have < 8) {
                have += input.read(buffer, have, 8 - have);
            }
            ByteBuffer numbers = ByteBuffer.wrap(buffer);
            int in = numbers.getInt();
            int out = numbers.getInt();
            while (in > 0) {
                in -= input.read(buffer);
            }
            for (; out > 0; out -= PACKET) {
                output.write(buffer, 0, PACKET);
            }
        }
    }

    private static void file(int bytes) throws IOException {
        File file = File.createTempFile("numbers", ".bin", new File("."));
        Files.write(file.toPath(), new byte[bytes]);
        Files.readAllBytes(file.toPath());
        Files.delete(file.toPath());
    }
}
