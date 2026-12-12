package android.content;

public abstract class Context {
    public static final String CLIPBOARD_SERVICE = "clipboard";

    public abstract Object getSystemService(String name);
    public abstract String getPackageName();
    public AttributionSource getAttributionSource() { throw new RuntimeException("stub"); }
}
