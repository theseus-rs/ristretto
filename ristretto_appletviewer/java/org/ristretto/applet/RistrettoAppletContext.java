package org.ristretto.applet;

import java.applet.Applet;
import java.applet.AppletContext;
import java.applet.AudioClip;
import java.awt.Desktop;
import java.awt.Image;
import java.awt.Toolkit;
import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.net.URL;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.Iterator;
import java.util.Map;
import java.util.Vector;
import javax.sound.sampled.AudioInputStream;
import javax.sound.sampled.AudioSystem;
import javax.sound.sampled.Clip;

/**
 * Clean-room {@link AppletContext} implementation for Ristretto's AppletViewer.
 */
public final class RistrettoAppletContext implements AppletContext {
    private final RistrettoAppletViewerFrame frame;
    private final Map<String, Applet> appletsByName = new HashMap<String, Applet>();
    private final Vector<Applet> applets = new Vector<Applet>();
    private final Map<String, InputStream> streams = new HashMap<String, InputStream>();
    private final Map<URL, Image> imageCache = new HashMap<URL, Image>();

    public RistrettoAppletContext(RistrettoAppletViewerFrame frame) {
        this.frame = frame;
    }

    public synchronized void registerApplet(String name, Applet applet) {
        if (applet != null && !applets.contains(applet)) {
            applets.add(applet);
        }
        if (name != null && !name.isEmpty() && applet != null) {
            appletsByName.put(name, applet);
        }
    }

    public synchronized void unregisterApplet(Applet applet) {
        applets.remove(applet);
        Iterator<Map.Entry<String, Applet>> it = appletsByName.entrySet().iterator();
        while (it.hasNext()) {
            if (it.next().getValue() == applet) {
                it.remove();
            }
        }
    }

    @Override
    public AudioClip getAudioClip(URL url) {
        return new RistrettoAudioClip(url);
    }

    @Override
    public synchronized Image getImage(URL url) {
        if (url == null) {
            return null;
        }
        Image cached = imageCache.get(url);
        if (cached != null) {
            return cached;
        }
        Image img = Toolkit.getDefaultToolkit().getImage(url);
        if (img != null) {
            imageCache.put(url, img);
        }
        return img;
    }

    @Override
    public synchronized Applet getApplet(String name) {
        if (name == null) {
            return null;
        }
        return appletsByName.get(name);
    }

    @Override
    public synchronized Enumeration<Applet> getApplets() {
        return Collections.enumeration(new Vector<Applet>(applets));
    }

    @Override
    public void showDocument(URL url) {
        showDocument(url, "_self");
    }

    @Override
    public void showDocument(URL url, String target) {
        if (url == null) {
            return;
        }
        String urlStr = url.toExternalForm();
        if (RistrettoAppletBridge.showDocument(urlStr, target != null ? target : "_self")) {
            return;
        }
        try {
            if (Desktop.isDesktopSupported()) {
                Desktop desktop = Desktop.getDesktop();
                if (desktop.isSupported(Desktop.Action.BROWSE)) {
                    desktop.browse(URI.create(urlStr));
                }
            }
        } catch (Exception ignored) {
            showStatus("Unable to open document: " + urlStr);
        }
    }

    @Override
    public void showStatus(String status) {
        String msg = status != null ? status : "";
        if (frame != null) {
            frame.setStatus(msg);
        }
        RistrettoAppletBridge.showStatus(msg);
    }

    @Override
    public synchronized void setStream(String key, InputStream stream) throws IOException {
        if (key == null) {
            return;
        }
        if (stream == null) {
            streams.remove(key);
        } else {
            streams.put(key, stream);
        }
    }

    @Override
    public synchronized InputStream getStream(String key) {
        return streams.get(key);
    }

    @Override
    public synchronized Iterator<String> getStreamKeys() {
        return Collections.unmodifiableSet(streams.keySet()).iterator();
    }

    private static final class RistrettoAudioClip implements AudioClip {
        private final URL url;
        private volatile Clip clip;

        RistrettoAudioClip(URL url) {
            this.url = url;
        }

        private synchronized Clip openClip() {
            if (clip != null && clip.isOpen()) {
                return clip;
            }
            if (url == null) {
                return null;
            }
            try {
                AudioInputStream ais = AudioSystem.getAudioInputStream(url);
                Clip c = AudioSystem.getClip();
                c.open(ais);
                clip = c;
                return c;
            } catch (Exception ignored) {
                return null;
            }
        }

        @Override
        public void play() {
            Clip c = openClip();
            if (c != null) {
                c.stop();
                c.setFramePosition(0);
                c.start();
            }
        }

        @Override
        public void loop() {
            Clip c = openClip();
            if (c != null) {
                c.stop();
                c.setFramePosition(0);
                c.loop(Clip.LOOP_CONTINUOUSLY);
            }
        }

        @Override
        public void stop() {
            Clip c = clip;
            if (c != null) {
                c.stop();
            }
        }
    }
}
