package android.os;

public final class SystemClock {
    private SystemClock() {}

    public static void sleep(long ms) {
        throw new RuntimeException("stub");
    }

    public static long uptimeMillis() {
        throw new RuntimeException("stub");
    }
}
