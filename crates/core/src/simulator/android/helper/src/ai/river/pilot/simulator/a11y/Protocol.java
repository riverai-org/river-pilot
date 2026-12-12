package ai.river.pilot.simulator.a11y;

import android.net.LocalServerSocket;
import android.net.LocalSocket;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/**
 * 4-byte big-endian length-prefixed UTF-8 JSON protocol with a 2-second pre-authentication read
 * deadline and constant-time {@link MessageDigest#isEqual} verification.
 */
final class Protocol {

    static final int AUTH_DEADLINE_MS = 2_000;
    static final int MAX_AUTH_REQUEST_BYTES = 512;
    static final int MAX_REQUEST_BYTES = 256 * 1024;
    static final int MAX_RESPONSE_BYTES = 4 * 1024 * 1024;

    private Protocol() {}

    /**
     * Authenticates and serves {@code client}. On {@code {"op":"quit"}}, disconnects
     * {@code UiAutomation} under {@code serviceLock} BEFORE acknowledging {@code {"ok":true}} so
     * callers of {@code release_a11y} never race the old {@code UiAutomation} owner.
     */
    static boolean serveClient(
        LocalSocket client,
        LocalServerSocket server,
        byte[] expectedSecret,
        AtomicBoolean running,
        CountDownLatch exitReady,
        Object serviceLock,
        A11yReader reader,
        ClipboardPaste clipboardPaste
    ) {
        try {
            long authDeadlineNs =
                System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(AUTH_DEADLINE_MS);
            InputStream rawIn = client.getInputStream();
            OutputStream rawOut = client.getOutputStream();
            DataInputStream in = new DataInputStream(rawIn);
            DataOutputStream out = new DataOutputStream(rawOut);

            JSONObject authReq = readAuthFrameWithDeadline(rawIn, client, authDeadlineNs);
            if (authReq == null || !"auth".equals(authReq.optString("op", ""))) {
                return false;
            }
            byte[] provided = authReq.optString("token", "").getBytes(StandardCharsets.UTF_8);
            if (!running.get() || !MessageDigest.isEqual(expectedSecret, provided)) {
                return false;
            }

            client.setSoTimeout(0);
            writeFrame(out, "{\"ok\":true}");

            while (running.get()) {
                JSONObject req;
                try {
                    req = readFrame(in);
                } catch (EOFException eof) {
                    return false;
                }
                if (req == null) {
                    return false;
                }
                String op = req.optString("op", "");
                if ("quit".equals(op)) {
                    boolean closedHere = false;
                    Throwable closeFailure = null;
                    synchronized (serviceLock) {
                        if (running.compareAndSet(true, false)) {
                            closedHere = true;
                            try {
                                reader.closeConfirmed();
                            } catch (Throwable err) {
                                closeFailure = err;
                            } finally {
                                Arrays.fill(expectedSecret, (byte) 0);
                            }
                        }
                    }
                    try {
                        String reply;
                        if (closeFailure != null) {
                            reply = errorJson("disconnecting UiAutomation failed: " + closeFailure);
                        } else if (!closedHere && !reader.isDisconnected()) {
                            reply = errorJson("disconnecting UiAutomation did not complete");
                        } else {
                            reply = "{\"ok\":true}";
                        }
                        writeFrame(out, reply);
                        try {
                            client.close();
                        } catch (IOException ignored) {
                        }
                    } finally {
                        if (closedHere) {
                            try {
                                server.close();
                            } catch (IOException ignored) {
                            }
                            exitReady.countDown();
                            System.exit(0);
                        }
                    }
                    return true;
                }
                String response;
                synchronized (serviceLock) {
                    if (!running.get()) {
                        return false;
                    }
                    response = dispatch(op, req, running, reader, clipboardPaste);
                }
                writeFrame(out, response);
            }
            return false;
        } catch (Throwable ignored) {
            return false;
        } finally {
            try {
                client.close();
            } catch (IOException ignored) {
            }
        }
    }

    private static String dispatch(
        String op,
        JSONObject req,
        AtomicBoolean running,
        A11yReader reader,
        ClipboardPaste clipboardPaste
    ) {
        try {
            if ("ping".equals(op)) {
                return "{\"ok\":true}";
            }
            if ("tree".equals(op)) {
                return reader.captureTreeJson();
            }
            if ("action".equals(op)) {
                return reader.performActionJson(req);
            }
            if ("paste".equals(op)) {
                if (clipboardPaste == null) {
                    return errorJson("clipboard service unavailable in shell process");
                }
                return clipboardPaste.pasteJson(reader, req, running);
            }
            return errorJson("unknown op: " + op);
        } catch (Throwable err) {
            return errorJson(String.valueOf(err));
        }
    }

    private static JSONObject readAuthFrameWithDeadline(
        InputStream in,
        LocalSocket client,
        long deadlineNs
    ) throws Exception {
        byte[] header = new byte[4];
        readExactBeforeDeadline(in, client, header, 4, deadlineNs);
        int len = ((header[0] & 0xFF) << 24)
            | ((header[1] & 0xFF) << 16)
            | ((header[2] & 0xFF) << 8)
            | (header[3] & 0xFF);
        if (len <= 0 || len > MAX_AUTH_REQUEST_BYTES) {
            throw new IOException("invalid auth frame length: " + len);
        }
        byte[] payload = new byte[len];
        readExactBeforeDeadline(in, client, payload, len, deadlineNs);
        return new JSONObject(new String(payload, StandardCharsets.UTF_8));
    }

    private static void readExactBeforeDeadline(
        InputStream in,
        LocalSocket client,
        byte[] dst,
        int len,
        long deadlineNs
    ) throws IOException {
        int off = 0;
        while (off < len) {
            long remNs = deadlineNs - System.nanoTime();
            if (remNs <= 0L) {
                throw new SocketTimeoutException("pre-auth deadline exceeded");
            }
            long remMs = Math.max(1L, (remNs + 999_999L) / 1_000_000L);
            client.setSoTimeout((int) Math.min(remMs, (long) AUTH_DEADLINE_MS));
            int n = in.read(dst, off, len - off);
            if (n < 0) {
                throw new EOFException("EOF during auth read");
            }
            off += n;
        }
    }

    private static JSONObject readFrame(DataInputStream in) throws Exception {
        int len = in.readInt();
        if (len <= 0 || len > MAX_REQUEST_BYTES) {
            throw new IOException("invalid frame length: " + len);
        }
        byte[] payload = new byte[len];
        in.readFully(payload);
        return new JSONObject(new String(payload, StandardCharsets.UTF_8));
    }

    private static void writeFrame(DataOutputStream out, String json) throws IOException {
        byte[] bytes = json.getBytes(StandardCharsets.UTF_8);
        if (bytes.length > MAX_RESPONSE_BYTES) {
            bytes = errorJson("response exceeded 4 MiB cap").getBytes(StandardCharsets.UTF_8);
        }
        out.writeInt(bytes.length);
        out.write(bytes);
        out.flush();
    }

    static String errorJson(String message) {
        StringBuilder sb = new StringBuilder(message.length() + 32);
        sb.append("{\"ok\":false,\"error\":\"");
        appendEscaped(sb, message);
        sb.append("\"}");
        return sb.toString();
    }

    static void appendEscaped(StringBuilder sb, CharSequence text) {
        if (text == null) {
            return;
        }
        int n = text.length();
        for (int i = 0; i < n; i++) {
            char c = text.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\b':
                    sb.append("\\b");
                    break;
                case '\f':
                    sb.append("\\f");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format("\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
                    break;
            }
        }
    }
}
