package org.ristretto.jnlp;

/**
 * Native bridge hooks implemented as Ristretto VM intrinsics for JNLP services so sandboxed JNLP
 * applications can safely access user-consented dialogs, browser navigation, and scoped
 * persistence muffins through {@code DisplayBackend} without bypassing {@code SandboxPolicy}.
 */
public final class RistrettoJnlpBridge {
    private RistrettoJnlpBridge() {}

    public static native boolean showDocument(String url);

    public static native String[] showOpenFileDialog(
            String pathHint, String[] extensions, boolean multiSelect);

    public static native String showSaveFileDialog(
            String pathHint, String[] extensions, String defaultName);

    public static native long persistenceCreate(String url, long maxSize);

    public static native byte[] persistenceRead(String url);

    public static native boolean persistenceWrite(String url, byte[] data);

    public static native boolean persistenceDelete(String url);

    public static native String[] persistenceList(String url);

    public static native int persistenceGetTag(String url);

    public static native boolean persistenceSetTag(String url, int tag);
}
