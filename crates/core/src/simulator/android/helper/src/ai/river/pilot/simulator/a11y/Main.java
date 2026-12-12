package ai.river.pilot.simulator.a11y;

import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Looper;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Authenticated on-device accessibility and Unicode clipboard helper started via
 * {@code CLASSPATH=/data/local/tmp/river-pilot-a11y-<sha>.dex app_process / ai.river.pilot.simulator.a11y.Main <socket>}.
 *
 * <p>Reads a 64-character hex secret from {@code stdin} (never passed in {@code argv}), connects
 * {@code UiAutomation} without suppressing user accessibility services, opens an abstract UNIX
 * socket, prints {@link #READY_LINE}, and serves length-prefixed JSON RPCs only to clients that
 * authenticate within {@link Protocol#AUTH_DEADLINE_MS}. Closes cleanly as soon as {@code stdin}
 * reaches EOF.
 */
public final class Main {

    public static final String READY_LINE = "RIVER_PILOT_A11Y_READY 1";
    private static final int EXPECTED_SECRET_HEX_LEN = 64;
    private static final int MAX_CONCURRENT_CLIENTS = 4;

    private Main() {}

    public static void main(String[] args) {
        if (args == null || args.length != 1 || args[0] == null || args[0].trim().isEmpty()) {
            System.err.println("missing abstract socket name argument");
            System.exit(2);
            return;
        }
        final String socketName = args[0].trim();
        final byte[] secretBytes;
        try {
            secretBytes = readSecretFromStdin();
        } catch (Throwable err) {
            System.err.println("reading stdin secret failed: " + err.getMessage());
            System.exit(2);
            return;
        }

        Looper.prepareMainLooper();
        final A11yReader reader;
        try {
            reader = A11yReader.connect();
        } catch (Throwable err) {
            System.err.println("connecting UiAutomation failed: " + err);
            Arrays.fill(secretBytes, (byte) 0);
            System.exit(3);
            return;
        }

        final LocalServerSocket server;
        try {
            server = new LocalServerSocket(socketName);
        } catch (Throwable err) {
            System.err.println("binding abstract socket failed: " + err);
            reader.close();
            Arrays.fill(secretBytes, (byte) 0);
            System.exit(4);
            return;
        }

        final AtomicBoolean running = new AtomicBoolean(true);
        final CountDownLatch exitReady = new CountDownLatch(1);
        final AtomicInteger activeClients = new AtomicInteger(0);
        final Object serviceLock = new Object();
        final ClipboardPaste clipboardPaste = ClipboardPaste.tryCreate();

        Runtime.getRuntime().addShutdownHook(new Thread(new Runnable() {
            @Override
            public void run() {
                shutdown(running, serviceLock, server, reader, secretBytes, exitReady);
            }
        }, "river-pilot-sigterm-hook"));

        Thread stdinWatch = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    byte[] sink = new byte[256];
                    while (System.in.read(sink) != -1) {
                        // Drain until host closes the shell,v2 stdin stream.
                    }
                } catch (IOException ignored) {
                    // Host stream closed.
                } finally {
                    shutdown(running, serviceLock, server, reader, secretBytes, exitReady);
                    try {
                        exitReady.await(5L, TimeUnit.SECONDS);
                    } catch (InterruptedException ignored) {
                        Thread.currentThread().interrupt();
                    }
                    // Exit explicitly after `exitReady` so a POSIX/Bionic `LocalServerSocket.accept()`
                    // that does not wake on cross-thread `server.close()` cannot strand the helper.
                    System.exit(0);
                }
            }
        }, "river-pilot-stdin-watch");
        stdinWatch.setDaemon(true);
        stdinWatch.start();

        System.out.println(READY_LINE);
        System.out.flush();

        try {
            while (running.get()) {
                final LocalSocket client;
                try {
                    client = server.accept();
                } catch (IOException acceptErr) {
                    if (!running.get()) {
                        break;
                    }
                    continue;
                }
                if (activeClients.incrementAndGet() > MAX_CONCURRENT_CLIENTS) {
                    activeClients.decrementAndGet();
                    try {
                        client.close();
                    } catch (IOException ignored) {
                    }
                    continue;
                }
                Thread clientWorker = new Thread(new Runnable() {
                    @Override
                    public void run() {
                        try {
                            Protocol.serveClient(
                                client,
                                server,
                                secretBytes,
                                running,
                                exitReady,
                                serviceLock,
                                reader,
                                clipboardPaste
                            );
                        } finally {
                            activeClients.decrementAndGet();
                        }
                    }
                }, "river-pilot-a11y-client");
                clientWorker.setDaemon(true);
                clientWorker.start();
            }
            try {
                exitReady.await(5L, TimeUnit.SECONDS);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        } finally {
            shutdown(running, serviceLock, server, reader, secretBytes, exitReady);
        }
        System.exit(0);
    }

    private static byte[] readSecretFromStdin() throws IOException {
        StringBuilder sb = new StringBuilder(EXPECTED_SECRET_HEX_LEN + 4);
        while (sb.length() <= EXPECTED_SECRET_HEX_LEN + 2) {
            int ch = System.in.read();
            if (ch == -1 || ch == '\n') {
                break;
            }
            if (ch != '\r') {
                sb.append((char) ch);
            }
        }
        String token = sb.toString().trim();
        if (token.length() != EXPECTED_SECRET_HEX_LEN) {
            throw new IOException("invalid secret length");
        }
        for (int i = 0; i < token.length(); i++) {
            char c = token.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex) {
                throw new IOException("invalid secret encoding");
            }
        }
        return token.getBytes(StandardCharsets.UTF_8);
    }

    static void shutdown(
        AtomicBoolean running,
        Object serviceLock,
        LocalServerSocket server,
        A11yReader reader,
        byte[] secretBytes,
        CountDownLatch exitReady
    ) {
        if (!running.compareAndSet(true, false)) {
            return;
        }
        try {
            // Acquire `serviceLock` so any in-flight `ClipboardPaste` completes restoring the
            // user's previous primary clip in its `finally` block before `System.exit(0)`.
            synchronized (serviceLock) {
                reader.close();
            }
        } finally {
            Arrays.fill(secretBytes, (byte) 0);
            try {
                server.close();
            } catch (IOException ignored) {
            }
            exitReady.countDown();
        }
    }
}
