package android.os;

public final class Build {
    private Build() {}

    public static final class VERSION {
        private VERSION() {}
        // Non-constant initializer ensures javac emits getstatic rather than inlining a literal.
        public static final int SDK_INT = Integer.parseInt("0");
    }
}
