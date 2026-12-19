export type DesktopPresetKind = 'swing' | 'awt' | 'applet' | 'jnlp' | 'jar';

export type DesktopPresetFile = {
  path: string;
  content: string;
};

export type DesktopRuntimeApp = {
  id: string;
  filename: string;
  label: string;
};

export type DesktopPreset = {
  id: string;
  label: string;
  kind: DesktopPresetKind;
  description: string;
  mainClass: string;
  args?: string[];
  entryFile?: string;
  runtimeApp?: DesktopRuntimeApp;
  files: DesktopPresetFile[];
};

export const DESKTOP_PRESETS: DesktopPreset[] = [
  {
    id: 'swingset',
    label: 'SwingSet Showcase',
    kind: 'swing',
    description:
      'Interactive Swing menus, L&F switcher, buttons, table, tree, sliders, and Java2D.',
    mainClass: 'SwingSetWeb',
    files: [
      {
        path: 'SwingSetWeb.java',
        content: `import java.awt.*;
import java.awt.event.*;
import java.awt.geom.*;
import java.util.concurrent.atomic.AtomicInteger;
import javax.sound.sampled.*;
import javax.swing.*;
import javax.swing.event.*;
import javax.swing.table.DefaultTableModel;
import javax.swing.tree.DefaultMutableTreeNode;

public class SwingSetWeb {
    public static void main(String[] args) {
        SwingUtilities.invokeLater(new Runnable() {
            @Override
            public void run() {
                buildAndShow();
            }
        });
    }

    private static void buildAndShow() {
        final JFrame frame = new JFrame("Ristretto SwingSet — Browser Edition");
        frame.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
        frame.setSize(760, 500);
        frame.setLocation(24, 20);

        final JLabel status = new JLabel("Ready — Running OpenJDK Swing in WebAssembly");
        status.setBorder(BorderFactory.createEmptyBorder(4, 10, 4, 10));

        JMenuBar mb = new JMenuBar();
        JMenu lafMenu = new JMenu("Look & Feel");
        for (final UIManager.LookAndFeelInfo info : UIManager.getInstalledLookAndFeels()) {
            if (!isLookAndFeelSupported(info.getClassName())) {
                continue;
            }
            JMenuItem mi = new JMenuItem(info.getName());
            mi.addActionListener(new ActionListener() {
                @Override
                public void actionPerformed(ActionEvent e) {
                    try {
                        UIManager.setLookAndFeel(info.getClassName());
                        SwingUtilities.updateComponentTreeUI(frame);
                        frame.validate();
                        frame.repaint();
                        status.setText("Look & Feel: " + info.getName());
                    } catch (Exception ex) {
                        status.setText("L&F error: " + ex.getMessage());
                    }
                }
            });
            lafMenu.add(mi);
        }
        mb.add(lafMenu);
        frame.setJMenuBar(mb);

        JTabbedPane tabs = new JTabbedPane();

        // Tab 1: Interactive Controls
        JPanel controls = new JPanel(new BorderLayout(12, 12));
        controls.setBorder(BorderFactory.createEmptyBorder(16, 16, 16, 16));
        JPanel btnRow = new JPanel(new FlowLayout(FlowLayout.LEFT, 10, 8));
        final AtomicInteger clicks = new AtomicInteger(0);
        final JLabel clickLbl = new JLabel("Clicks: 0");
        clickLbl.setFont(clickLbl.getFont().deriveFont(Font.BOLD, 15f));
        JButton clickBtn = new JButton("Click Me!");
        clickBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                int n = clicks.incrementAndGet();
                clickLbl.setText("Clicks: " + n);
                status.setText("Button clicked " + n + " time(s)");
                playTone(523.25 + (n % 5) * 65.0);
            }
        });
        btnRow.add(clickBtn);
        btnRow.add(clickLbl);
        final boolean[] aaEnabled = { true };
        final JCheckBox aaBox = new JCheckBox("Antialiased", true);
        btnRow.add(aaBox);
        btnRow.add(new JToggleButton("Toggle"));

        JPanel sliderPanel = new JPanel(new GridLayout(4, 1, 6, 6));
        final JProgressBar progress = new JProgressBar(0, 100);
        progress.setValue(60);
        progress.setStringPainted(true);
        final JSlider slider = new JSlider(0, 100, 60);
        slider.setPaintTicks(true);
        slider.setMajorTickSpacing(25);
        slider.addChangeListener(new ChangeListener() {
            @Override
            public void stateChanged(ChangeEvent e) {
                progress.setValue(slider.getValue());
                status.setText("Progress: " + slider.getValue() + "%");
            }
        });
        sliderPanel.add(new JLabel("Progress Bar & Slider:"));
        sliderPanel.add(progress);
        sliderPanel.add(slider);

        final JTextField field = new JTextField("Type directly into this Swing JTextField!", 30);
        sliderPanel.add(field);

        controls.add(btnRow, BorderLayout.NORTH);
        controls.add(sliderPanel, BorderLayout.CENTER);
        tabs.addTab("Controls", controls);

        // Tabs 2 & 3 are lazily populated on first selection to keep initial startup crisp.
        final JPanel tableSlot = new JPanel(new BorderLayout());
        tabs.addTab("Table", tableSlot);
        final JPanel treeSlot = new JPanel(new BorderLayout());
        tabs.addTab("Tree & Java2D", treeSlot);

        final boolean[] tabBuilt = { true, false, false };
        final Timer[] animTimer = { null };
        final JComponent[] j2dRef = { null };

        aaBox.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                aaEnabled[0] = aaBox.isSelected();
                status.setText("Antialiasing: " + (aaEnabled[0] ? "ON" : "OFF"));
                if (j2dRef[0] != null) j2dRef[0].repaint();
            }
        });

        tabs.addChangeListener(new ChangeListener() {
            @Override
            public void stateChanged(ChangeEvent e) {
                int idx = tabs.getSelectedIndex();
                if (idx == 1 && !tabBuilt[1]) {
                    tabBuilt[1] = true;
                    String[] cols = { "Component", "Toolkit", "Status" };
                    Object[][] rows = {
                        { "JFrame / JPanel", "XToolkit (WASI)", "Active" },
                        { "JButton / JSlider", "Metal & Nimbus L&F", "Active" },
                        { "Graphics2D / Fonts", "Pure-Rust swash", "Active" },
                        { "Audio / MIDI", "Web Audio Bridge", "Active" }
                    };
                    JTable table = new JTable(new DefaultTableModel(rows, cols));
                    table.setRowHeight(24);
                    tableSlot.add(new JScrollPane(table), BorderLayout.CENTER);
                    tableSlot.revalidate();
                    tableSlot.repaint();
                } else if (idx == 2 && !tabBuilt[2]) {
                    tabBuilt[2] = true;
                    DefaultMutableTreeNode root = new DefaultMutableTreeNode("Ristretto");
                    DefaultMutableTreeNode swingNode = new DefaultMutableTreeNode("Swing");
                    swingNode.add(new DefaultMutableTreeNode("JFrame"));
                    swingNode.add(new DefaultMutableTreeNode("JTable"));
                    swingNode.add(new DefaultMutableTreeNode("JTree"));
                    root.add(swingNode);
                    JTree tree = new JTree(root);
                    tree.expandRow(0);
                    tree.expandRow(1);
                    final JPanel canvas = new JPanel() {
                        private final BasicStroke curveStroke = new BasicStroke(3f);
                        private final Color bgTop = new Color(0x0F172A);
                        private final Color bgBottom = new Color(0x1E3A5F);
                        private final Color curveColor = new Color(0x38BDF8);
                        private final Font labelFont = new Font("SansSerif", Font.BOLD, 16);
                        private final CubicCurve2D.Double curve = new CubicCurve2D.Double();
                        private double t = 0.0;
                        private java.awt.image.BufferedImage bgCache;
                        private int bgW = -1, bgH = -1;
                        {
                            setOpaque(true);
                            animTimer[0] = new Timer(60, new ActionListener() {
                                @Override
                                public void actionPerformed(ActionEvent ev) {
                                    t += 0.1;
                                    repaint();
                                }
                            });
                        }
                        @Override
                        protected void paintComponent(Graphics g) {
                            Graphics2D g2 = (Graphics2D) g;
                            int w = getWidth(), h = getHeight();
                            if (w <= 0 || h <= 0) return;
                            if (bgCache == null || bgW != w || bgH != h) {
                                bgW = w;
                                bgH = h;
                                bgCache = new java.awt.image.BufferedImage(
                                    w, h, java.awt.image.BufferedImage.TYPE_INT_RGB);
                                Graphics2D bg = bgCache.createGraphics();
                                bg.setPaint(new GradientPaint(0, 0, bgTop, w, h, bgBottom));
                                bg.fillRect(0, 0, w, h);
                                bg.dispose();
                            }
                            g2.drawImage(bgCache, 0, 0, null);
                            g2.setRenderingHint(
                                RenderingHints.KEY_ANTIALIASING,
                                aaEnabled[0] ? RenderingHints.VALUE_ANTIALIAS_ON : RenderingHints.VALUE_ANTIALIAS_OFF);
                            g2.setColor(curveColor);
                            g2.setStroke(curveStroke);
                            curve.setCurve(20, h / 2.0, w * 0.33, h / 2.0 + Math.sin(t) * 70, w * 0.66, h / 2.0 + Math.cos(t) * 70, w - 20, h / 2.0);
                            g2.draw(curve);
                            g2.setColor(Color.WHITE);
                            g2.setFont(labelFont);
                            g2.drawString("Pure-Rust Java2D in WASM", 20, 34);
                        }
                    };
                    j2dRef[0] = canvas;
                    JSplitPane split = new JSplitPane(JSplitPane.HORIZONTAL_SPLIT, new JScrollPane(tree), canvas);
                    split.setDividerLocation(180);
                    treeSlot.add(split, BorderLayout.CENTER);
                    treeSlot.revalidate();
                    treeSlot.repaint();
                }
                if (animTimer[0] != null) {
                    if (idx == 2) animTimer[0].start();
                    else animTimer[0].stop();
                }
            }
        });

        frame.add(tabs, BorderLayout.CENTER);
        frame.add(status, BorderLayout.SOUTH);
        frame.setVisible(true);
        System.out.println("SwingSetWeb window opened.");
    }

    private static boolean isLookAndFeelSupported(String className) {
        if (className == null) {
            return false;
        }
        if (className.startsWith("javax.swing.plaf.")
                || className.equals("com.sun.java.swing.plaf.motif.MotifLookAndFeel")) {
            return true;
        }
        try {
            Class<?> clazz = Class.forName(className);
            Object inst = clazz.getDeclaredConstructor().newInstance();
            return (inst instanceof LookAndFeel)
                    && ((LookAndFeel) inst).isSupportedLookAndFeel();
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static void playTone(final double freq) {
        Thread th = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    float sr = 22050f;
                    int n = 1600;
                    byte[] pcm = new byte[n * 2];
                    for (int i = 0; i < n; i++) {
                        double env = 1.0 - (double) i / n;
                        short s = (short) (Math.sin(2.0 * Math.PI * freq * i / sr) * env * 9000.0);
                        pcm[i * 2] = (byte) (s & 0xFF);
                        pcm[i * 2 + 1] = (byte) ((s >>> 8) & 0xFF);
                    }
                    AudioFormat fmt = new AudioFormat(sr, 16, 1, true, false);
                    SourceDataLine line = AudioSystem.getSourceDataLine(fmt);
                    line.open(fmt);
                    line.start();
                    line.write(pcm, 0, pcm.length);
                    line.close();
                } catch (Exception ignored) {}
            }
        });
        th.setDaemon(true);
        th.start();
    }
}
`,
      },
    ],
  },
  {
    id: 'awt-classic',
    label: 'AWT Classic',
    kind: 'awt',
    description: 'Classic java.awt.Frame, Canvas Java2D drawing, Buttons, and mouse tracking.',
    mainClass: 'AwtClassicDemo',
    files: [
      {
        path: 'AwtClassicDemo.java',
        content: `import java.awt.*;
import java.awt.event.*;

public class AwtClassicDemo {
    private static int accentIndex = 0;
    private static final Color[] PALETTE = {
        new Color(0x2563EB), new Color(0x059669), new Color(0xD97706), new Color(0xDC2626)
    };

    public static void main(String[] args) {
        final Frame frame = new Frame("Ristretto AWT Classic");
        frame.setLayout(new BorderLayout(8, 8));

        final Label info = new Label("Click the canvas or press 'Cycle Color'");
        final int[] dot = { 240, 140 };
        final Canvas canvas = new Canvas() {
            @Override
            public void paint(Graphics g) {
                int w = getWidth(), h = getHeight();
                g.setColor(new Color(0x1E293B));
                g.fillRect(0, 0, w, h);
                g.setColor(PALETTE[accentIndex % PALETTE.length]);
                g.fillRoundRect(20, 20, Math.max(40, w - 40), Math.max(40, h - 40), 18, 18);
                g.setColor(Color.YELLOW);
                g.fillOval(dot[0] - 18, dot[1] - 18, 36, 36);
                g.setColor(Color.WHITE);
                g.drawString("Classic java.awt.Frame + Canvas", 36, 52);
                g.drawString("Dot @ (" + dot[0] + ", " + dot[1] + ")", 36, 74);
            }
        };
        canvas.setPreferredSize(new Dimension(520, 300));
        canvas.addMouseListener(new MouseAdapter() {
            @Override
            public void mousePressed(MouseEvent e) {
                dot[0] = e.getX();
                dot[1] = e.getY();
                info.setText("Canvas clicked at (" + e.getX() + ", " + e.getY() + ")");
                canvas.repaint();
            }
        });

        Panel bar = new Panel(new FlowLayout(FlowLayout.LEFT));
        Button colorBtn = new Button("Cycle Color");
        colorBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                accentIndex++;
                info.setText("Color index: " + (accentIndex % PALETTE.length));
                canvas.repaint();
            }
        });
        bar.add(colorBtn);
        bar.add(info);

        frame.add(bar, BorderLayout.NORTH);
        frame.add(canvas, BorderLayout.CENTER);
        frame.addWindowListener(new WindowAdapter() {
            @Override
            public void windowClosing(WindowEvent e) {
                frame.dispose();
            }
        });
        frame.pack();
        frame.setLocation(40, 30);
        frame.setVisible(true);
        System.out.println("AwtClassicDemo frame opened.");
    }
}
`,
      },
    ],
  },
  {
    id: 'applet-liveconnect',
    label: 'Applet + LiveConnect',
    kind: 'applet',
    description: 'JApplet launched via <applet> HTML tag with netscape.javascript.JSObject bridge.',
    mainClass: 'LiveConnectApplet',
    entryFile: 'applet.html',
    files: [
      {
        path: 'applet.html',
        content: `<!DOCTYPE html>
<html>
<body>
  <applet code="LiveConnectApplet.class" name="liveDemo" width="540" height="340">
    <param name="greeting" value="Hello from &lt;applet&gt; HTML parameter!" />
  </applet>
</body>
</html>
`,
      },
      {
        path: 'LiveConnectApplet.java',
        content: `import java.awt.*;
import java.awt.event.*;
import javax.swing.*;
import netscape.javascript.JSObject;

public class LiveConnectApplet extends JApplet {
    private JLabel statusLabel;
    private int calls = 0;

    @Override
    public void init() {
        String greeting = getParameter("greeting");
        if (greeting == null) greeting = "Hello Ristretto Applet!";

        JPanel panel = new JPanel(new BorderLayout(10, 10));
        panel.setBorder(BorderFactory.createEmptyBorder(16, 16, 16, 16));

        JLabel title = new JLabel(greeting, SwingConstants.CENTER);
        title.setFont(new Font("SansSerif", Font.BOLD, 16));

        statusLabel = new JLabel("Click below to call JavaScript via JSObject.eval()", SwingConstants.CENTER);

        JButton jsBtn = new JButton("Call Host JavaScript (LiveConnect)");
        jsBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                calls++;
                try {
                    JSObject win = JSObject.getWindow(LiveConnectApplet.this);
                    Object docTitle = win.eval("document.title");
                    Object res = win.eval("window.__ristrettoLiveConnect(" + calls + ")");
                    String detail = res != null
                        ? ("JS returned: " + res)
                        : ("Dispatched call #" + calls + " to " + docTitle + " (see bar below)");
                    statusLabel.setText(detail);
                    getAppletContext().showStatus("LiveConnect call #" + calls + " -> " + detail);
                } catch (Exception ex) {
                    statusLabel.setText("LiveConnect error: " + ex.getMessage());
                }
            }
        });

        panel.add(title, BorderLayout.NORTH);
        panel.add(statusLabel, BorderLayout.CENTER);
        panel.add(jsBtn, BorderLayout.SOUTH);
        setContentPane(panel);
        System.out.println("LiveConnectApplet initialized.");
    }
}
`,
      },
    ],
  },
  {
    id: 'jnlp-webstart',
    label: 'JNLP Web Start',
    kind: 'jnlp',
    description:
      'JSR-56 .jnlp descriptor exercising javax.jnlp.BasicService and PersistenceService.',
    mainClass: 'JnlpNotesApp',
    entryFile: 'app.jnlp',
    files: [
      {
        path: 'app.jnlp',
        content: `<?xml version="1.0" encoding="utf-8"?>
<jnlp spec="6.0+" codebase="file:///workspace/" href="app.jnlp">
  <information>
    <title>Ristretto JNLP Notes</title>
    <vendor>Ristretto Project</vendor>
    <description>Demonstrates javax.jnlp.ServiceManager, BasicService, and PersistenceService</description>
    <offline-allowed/>
  </information>
  <resources>
    <java version="1.8+"/>
    <property name="jnlp.app.banner" value="Launched via Ristretto JNLP (JSR-56)" />
  </resources>
  <application-desc main-class="JnlpNotesApp">
    <argument>Welcome from JNLP argument!</argument>
  </application-desc>
</jnlp>
`,
      },
      {
        path: 'JnlpNotesApp.java',
        content: `import java.awt.*;
import java.awt.event.*;
import java.io.*;
import java.net.URL;
import javax.jnlp.*;
import javax.swing.*;

public class JnlpNotesApp {
    public static void main(final String[] args) {
        SwingUtilities.invokeLater(new Runnable() {
            @Override
            public void run() {
                buildUi(args);
            }
        });
    }

    private static void buildUi(String[] args) {
        JFrame f = new JFrame("Ristretto JNLP Web Start Demo");
        f.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
        f.setSize(580, 380);
        f.setLocation(48, 36);

        String banner = System.getProperty("jnlp.app.banner", "JNLP Application");
        String arg0 = (args != null && args.length > 0) ? args[0] : "";

        JPanel root = new JPanel(new BorderLayout(10, 10));
        root.setBorder(BorderFactory.createEmptyBorder(14, 14, 14, 14));

        final JTextArea log = new JTextArea();
        log.setEditable(false);
        log.append(banner + "\\n");
        if (!arg0.isEmpty()) log.append("Arg[0]: " + arg0 + "\\n");

        try {
            BasicService bs = (BasicService) ServiceManager.lookup("javax.jnlp.BasicService");
            log.append("BasicService.getCodeBase(): " + bs.getCodeBase() + "\\n");
            log.append("BasicService.isOffline(): " + bs.isOffline() + "\\n");
            String[] names = ServiceManager.getServiceNames();
            log.append("Registered javax.jnlp services (" + names.length + "):\\n");
            for (String n : names) log.append("  - " + n + "\\n");
        } catch (Exception ex) {
            log.append("ServiceManager lookup error: " + ex + "\\n");
        }

        JButton saveBtn = new JButton("Test PersistenceService Muffin");
        saveBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                try {
                    BasicService bs = (BasicService) ServiceManager.lookup("javax.jnlp.BasicService");
                    PersistenceService ps = (PersistenceService) ServiceManager.lookup("javax.jnlp.PersistenceService");
                    URL muffinUrl = new URL(bs.getCodeBase(), "demo-note");
                    ps.create(muffinUrl, 4096);
                    FileContents fc = ps.get(muffinUrl);
                    try (OutputStream os = fc.getOutputStream(true)) {
                        os.write("Saved in Ristretto PersistenceService!".getBytes("UTF-8"));
                    }
                    FileContents readBack = ps.get(muffinUrl);
                    byte[] buf = new byte[(int) readBack.getLength()];
                    try (InputStream is = readBack.getInputStream()) {
                        is.read(buf);
                    }
                    log.append("Muffin round-trip OK: " + new String(buf, "UTF-8") + "\\n");
                } catch (Exception ex) {
                    log.append("PersistenceService error: " + ex + "\\n");
                }
            }
        });

        root.add(new JScrollPane(log), BorderLayout.CENTER);
        root.add(saveBtn, BorderLayout.SOUTH);
        f.setContentPane(root);
        f.setVisible(true);
        System.out.println("JnlpNotesApp started.");
    }
}
`,
      },
    ],
  },
  {
    id: 'jpc-freedos',
    label: 'FreeDOS 1.4 (JPC x86)',
    kind: 'jar',
    description:
      'Modern FreeDOS 1.4 operating system running inside the pure-Java JPC x86 PC emulator with a clean C: hard drive.',
    mainClass: 'org.ristretto.jpc.RistrettoJpcLauncher',
    args: ['--freedos'],
    runtimeApp: {
      id: 'jpc',
      filename: 'jpc.jar',
      label: 'JPC x86 Emulator',
    },
    files: [],
  },
  {
    id: 'jpc-linux',
    label: 'Linux (JPC x86)',
    kind: 'jar',
    description:
      'Bootable x86 Linux system with an interactive shell running inside the pure-Java JPC x86 PC emulator.',
    mainClass: 'org.ristretto.jpc.RistrettoJpcLauncher',
    args: ['--linux'],
    runtimeApp: {
      id: 'jpc',
      filename: 'jpc.jar',
      label: 'JPC x86 Emulator',
    },
    files: [],
  },
  {
    id: 'jpc-doom',
    label: 'DOOM Shareware v1.9 (JPC x86)',
    kind: 'jar',
    description:
      'Boots FreeDOS inside the JPC x86 emulator and automatically launches Shareware DOOM v1.9 with Sound Blaster and AdLib audio.',
    mainClass: 'org.ristretto.jpc.RistrettoJpcLauncher',
    args: ['--doom'],
    runtimeApp: {
      id: 'jpc',
      filename: 'jpc.jar',
      label: 'JPC x86 Emulator',
    },
    files: [],
  },
];
