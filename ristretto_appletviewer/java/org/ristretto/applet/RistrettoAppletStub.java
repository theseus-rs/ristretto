package org.ristretto.applet;

import java.applet.AppletContext;
import java.applet.AppletStub;
import java.net.URL;
import java.util.HashMap;
import java.util.Locale;
import java.util.Map;

/**
 * Clean-room {@link AppletStub} implementation backed by {@link RistrettoAppletViewerFrame}.
 */
public final class RistrettoAppletStub implements AppletStub {
    private final URL documentBase;
    private final URL codeBase;
    private final Map<String, String> params = new HashMap<String, String>();
    private final RistrettoAppletContext context;
    private final RistrettoAppletViewerFrame frame;
    private volatile boolean active;

    public RistrettoAppletStub(
            URL documentBase,
            URL codeBase,
            Map<String, String> parameters,
            RistrettoAppletContext context,
            RistrettoAppletViewerFrame frame) {
        this.documentBase = documentBase;
        this.codeBase = codeBase;
        if (parameters != null) {
            for (Map.Entry<String, String> entry : parameters.entrySet()) {
                if (entry.getKey() != null) {
                    this.params.put(entry.getKey().toLowerCase(Locale.ROOT), entry.getValue());
                }
            }
        }
        this.context = context;
        this.frame = frame;
    }

    public void setActive(boolean active) {
        this.active = active;
    }

    @Override
    public boolean isActive() {
        return active;
    }

    @Override
    public URL getDocumentBase() {
        return documentBase;
    }

    @Override
    public URL getCodeBase() {
        return codeBase;
    }

    @Override
    public String getParameter(String name) {
        if (name == null) {
            return null;
        }
        return params.get(name.toLowerCase(Locale.ROOT));
    }

    @Override
    public AppletContext getAppletContext() {
        return context;
    }

    @Override
    public void appletResize(int width, int height) {
        if (frame != null && width > 0 && height > 0) {
            frame.resizeApplet(width, height);
        }
    }
}
