package org.ristretto.applet;

import java.applet.Applet;
import java.awt.BorderLayout;
import java.awt.Color;
import java.awt.Dialog;
import java.awt.Dimension;
import java.awt.Frame;
import java.awt.Graphics;
import java.awt.Label;
import java.awt.Menu;
import java.awt.MenuBar;
import java.awt.MenuItem;
import java.awt.Panel;
import java.awt.PrintJob;
import java.awt.TextArea;
import java.awt.Toolkit;
import java.awt.event.ActionEvent;
import java.awt.event.ActionListener;
import java.awt.event.WindowAdapter;
import java.awt.event.WindowEvent;
import java.io.ObjectInputStream;
import java.net.URL;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Classic AppletViewer top-level frame hosting {@link java.applet.Applet} and
 * {@link javax.swing.JApplet} instances with full lifecycle management and standard Applet menu.
 */
public final class RistrettoAppletViewerFrame extends Frame {
    private static final AtomicInteger OPEN_FRAMES = new AtomicInteger(0);
    private static volatile RistrettoAppletViewerFrame lastInstance;

    private final String code;
    private final String serializedObject;
    private final String appletName;
    private final URL documentBase;
    private final URL codeBase;
    private final Map<String, String> parameters;
    private final String originalTag;
    private final int initialWidth;
    private final int initialHeight;
    private final boolean exitOnLastClose;

    private final RistrettoAppletContext context;
    private final RistrettoAppletStub stub;
    private final Panel contentHolder;
    private final Label statusLabel;

    private volatile Applet applet;
    private volatile boolean initialized;
    private volatile boolean started;
    private volatile boolean destroyed;

    public RistrettoAppletViewerFrame(
            String code,
            String serializedObject,
            String appletName,
            URL documentBase,
            URL codeBase,
            int width,
            int height,
            Map<String, String> parameters,
            String originalTag,
            boolean exitOnLastClose) {
        super("Applet Viewer: " + (code != null && !code.isEmpty() ? code : appletName));
        this.code = code;
        this.serializedObject = serializedObject;
        this.appletName = appletName != null ? appletName : "";
        this.documentBase = documentBase;
        this.codeBase = codeBase;
        this.initialWidth = Math.max(width, 64);
        this.initialHeight = Math.max(height, 48);
        this.parameters = new LinkedHashMap<String, String>();
        if (parameters != null) {
            this.parameters.putAll(parameters);
        }
        this.originalTag = originalTag != null ? originalTag : "";
        this.exitOnLastClose = exitOnLastClose;

        this.context = new RistrettoAppletContext(this);
        this.stub = new RistrettoAppletStub(documentBase, codeBase, this.parameters, context, this);

        setLayout(new BorderLayout());
        setMenuBar(buildMenuBar());

        this.contentHolder = new Panel(new BorderLayout());
        this.contentHolder.setPreferredSize(new Dimension(this.initialWidth, this.initialHeight));
        this.contentHolder.setBackground(Color.WHITE);
        add(contentHolder, BorderLayout.CENTER);

        this.statusLabel = new Label("Applet loading...");
        this.statusLabel.setBackground(new Color(0xEE, 0xEE, 0xEE));
        add(statusLabel, BorderLayout.SOUTH);

        addWindowListener(new WindowAdapter() {
            @Override
            public void windowClosing(WindowEvent e) {
                closeFrame();
            }
        });

        OPEN_FRAMES.incrementAndGet();
        lastInstance = this;
        pack();
        setLocation(36, 28);
    }

    public static RistrettoAppletViewerFrame getLastInstance() {
        return lastInstance;
    }

    public Applet getApplet() {
        return applet;
    }

    public boolean isAppletInitialized() {
        return initialized;
    }

    public boolean isAppletStarted() {
        return started;
    }

    public boolean isAppletDestroyed() {
        return destroyed;
    }

    public String getStatus() {
        return statusLabel.getText();
    }

    public void setStatus(String message) {
        statusLabel.setText(message != null ? message : "");
    }

    public void resizeApplet(int width, int height) {
        contentHolder.setPreferredSize(new Dimension(width, height));
        if (applet != null) {
            applet.setSize(width, height);
        }
        pack();
        validate();
        repaint();
    }

    private MenuBar buildMenuBar() {
        MenuBar bar = new MenuBar();
        Menu menu = new Menu("Applet");

        addItem(menu, "Restart", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                restartApplet();
            }
        });
        addItem(menu, "Reload", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                reloadApplet();
            }
        });
        addItem(menu, "Stop", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                stopApplet();
            }
        });
        addItem(menu, "Start", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                startApplet();
            }
        });
        menu.addSeparator();
        addItem(menu, "Clone...", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                cloneApplet();
            }
        });
        addItem(menu, "Tag...", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                showInfoDialog("Applet Tag", originalTag.isEmpty() ? "<applet code=\"" + code + "\">" : originalTag);
            }
        });
        addItem(menu, "Info...", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                showAppletInfo();
            }
        });
        addItem(menu, "Print...", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                printApplet();
            }
        });
        menu.addSeparator();
        addItem(menu, "Close", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                closeFrame();
            }
        });
        addItem(menu, "Quit", new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                destroyApplet();
                dispose();
                if (exitOnLastClose) {
                    System.exit(0);
                }
            }
        });

        bar.add(menu);
        return bar;
    }

    private static void addItem(Menu menu, String label, ActionListener listener) {
        MenuItem item = new MenuItem(label);
        item.addActionListener(listener);
        menu.add(item);
    }

    public void loadAndStart() throws Exception {
        instantiateAndInit();
        setVisible(true);
        startApplet();
    }

    public void instantiateAndInit() throws Exception {
        Applet instance = instantiateApplet();
        this.applet = instance;
        this.destroyed = false;
        instance.setStub(stub);
        context.registerApplet(appletName, instance);
        contentHolder.removeAll();
        contentHolder.add(instance, BorderLayout.CENTER);
        instance.setSize(initialWidth, initialHeight);
        validate();
        setStatus("Initializing applet...");
        instance.init();
        this.initialized = true;
        validate();
        setStatus("Applet initialized.");
    }

    private Applet instantiateApplet() throws Exception {
        ClassLoader cl = Thread.currentThread().getContextClassLoader();
        if (cl == null) {
            cl = RistrettoAppletViewerFrame.class.getClassLoader();
        }
        if (serializedObject != null && !serializedObject.isEmpty()) {
            URL resUrl = new URL(codeBase, serializedObject);
            try (ObjectInputStream ois = new ObjectInputStream(resUrl.openStream())) {
                Object obj = ois.readObject();
                if (obj instanceof Applet) {
                    return (Applet) obj;
                }
            }
        }
        String className = code;
        if (className.endsWith(".class")) {
            className = className.substring(0, className.length() - 6);
        }
        className = className.replace('/', '.');
        Class<?> cls = Class.forName(className, true, cl);
        Object obj = cls.getDeclaredConstructor().newInstance();
        if (!(obj instanceof Applet)) {
            throw new IllegalArgumentException("Class " + className + " does not extend java.applet.Applet");
        }
        return (Applet) obj;
    }

    public void startApplet() {
        Applet a = this.applet;
        if (a != null && !started) {
            stub.setActive(true);
            started = true;
            setStatus("Applet started.");
            a.start();
            a.validate();
            a.repaint();
        }
    }

    public void stopApplet() {
        Applet a = this.applet;
        if (a != null && started) {
            started = false;
            stub.setActive(false);
            a.stop();
            setStatus("Applet stopped.");
        }
    }

    public void destroyApplet() {
        stopApplet();
        Applet a = this.applet;
        if (a != null && !destroyed) {
            destroyed = true;
            a.destroy();
            context.unregisterApplet(a);
            contentHolder.removeAll();
            setStatus("Applet destroyed.");
        }
    }

    public void restartApplet() {
        stopApplet();
        startApplet();
    }

    public void reloadApplet() {
        destroyApplet();
        try {
            instantiateAndInit();
            startApplet();
        } catch (Exception ex) {
            setStatus("Reload failed: " + ex.getMessage());
        }
    }

    private void cloneApplet() {
        try {
            RistrettoAppletViewerFrame copy = new RistrettoAppletViewerFrame(
                    code,
                    serializedObject,
                    appletName,
                    documentBase,
                    codeBase,
                    initialWidth,
                    initialHeight,
                    parameters,
                    originalTag,
                    exitOnLastClose);
            copy.setLocation(getX() + 30, getY() + 30);
            copy.loadAndStart();
        } catch (Exception ex) {
            setStatus("Clone failed: " + ex.getMessage());
        }
    }

    private void showAppletInfo() {
        StringBuilder sb = new StringBuilder();
        Applet a = this.applet;
        if (a != null) {
            String info = a.getAppletInfo();
            sb.append(info != null ? info : "No applet info provided.");
            sb.append("\n\nParameters:\n");
            String[][] pinfo = a.getParameterInfo();
            if (pinfo != null && pinfo.length > 0) {
                for (String[] row : pinfo) {
                    if (row != null) {
                        for (int i = 0; i < row.length; i++) {
                            if (i > 0) {
                                sb.append(" | ");
                            }
                            sb.append(row[i]);
                        }
                        sb.append('\n');
                    }
                }
            } else {
                sb.append("(none declared)\n");
            }
        }
        showInfoDialog("Applet Info", sb.toString());
    }

    private void showInfoDialog(String title, String body) {
        final Dialog dlg = new Dialog(this, title, false);
        dlg.setLayout(new BorderLayout());
        TextArea area = new TextArea(body, 12, 52, TextArea.SCROLLBARS_VERTICAL_ONLY);
        area.setEditable(false);
        dlg.add(area, BorderLayout.CENTER);
        dlg.addWindowListener(new WindowAdapter() {
            @Override
            public void windowClosing(WindowEvent e) {
                dlg.dispose();
            }
        });
        dlg.pack();
        dlg.setLocationRelativeTo(this);
        dlg.setVisible(true);
    }

    private void printApplet() {
        Applet a = this.applet;
        if (a == null) {
            return;
        }
        PrintJob job = Toolkit.getDefaultToolkit().getPrintJob(this, getTitle(), null);
        if (job != null) {
            Graphics g = job.getGraphics();
            if (g != null) {
                a.printAll(g);
                g.dispose();
            }
            job.end();
        }
    }

    public void closeFrame() {
        destroyApplet();
        dispose();
        if (OPEN_FRAMES.decrementAndGet() <= 0 && exitOnLastClose) {
            System.exit(0);
        }
    }

    /**
     * Entry point invoked by {@code ristretto_appletviewer}.
     *
     * @param code applet class name
     * @param serializedObject optional serialized applet resource
     * @param appletName optional applet name
     * @param documentBaseUrl document base URL string
     * @param codeBaseUrl code base URL string
     * @param width initial applet width
     * @param height initial applet height
     * @param paramKeys parameter keys
     * @param paramValues parameter values
     * @param originalTag raw HTML tag string
     * @param exitOnLastClose whether closing the last window calls {@code System.exit(0)}
     */
    public static RistrettoAppletViewerFrame launch(
            String code,
            String serializedObject,
            String appletName,
            String documentBaseUrl,
            String codeBaseUrl,
            int width,
            int height,
            String[] paramKeys,
            String[] paramValues,
            String originalTag,
            boolean exitOnLastClose) throws Exception {
        URL docBase = new URL(documentBaseUrl);
        URL cb = new URL(codeBaseUrl);
        Map<String, String> params = new LinkedHashMap<String, String>();
        if (paramKeys != null && paramValues != null) {
            int n = Math.min(paramKeys.length, paramValues.length);
            for (int i = 0; i < n; i++) {
                params.put(paramKeys[i], paramValues[i]);
            }
        }
        RistrettoAppletViewerFrame frame = new RistrettoAppletViewerFrame(
                code,
                serializedObject,
                appletName,
                docBase,
                cb,
                width,
                height,
                params,
                originalTag,
                exitOnLastClose);
        frame.loadAndStart();
        return frame;
    }
}
