package org.ristretto.applet;

/**
 * Native bridge methods implemented as Ristretto VM intrinsics connecting
 * {@code AppletContext} to {@code DisplayBackend}.
 */
public final class RistrettoAppletBridge {
    private RistrettoAppletBridge() {}

    public static native boolean showDocument(String url, String target);

    public static native void showStatus(String status);
}
