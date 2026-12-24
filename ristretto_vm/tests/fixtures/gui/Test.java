import java.awt.*;
import java.awt.event.*;
import java.awt.image.BufferedImage;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import javax.swing.*;

public final class Test {
    private static volatile JFrame swingFrame;
    private static volatile JButton swingButton;
    private static volatile JLabel swingLabel;
    private static volatile JTextField swingField;
    private static final AtomicInteger clickCount = new AtomicInteger(0);

    public static int checkHeadful() {
        if (GraphicsEnvironment.isHeadless()) {
            throw new IllegalStateException("Expected headful GraphicsEnvironment");
        }
        GraphicsEnvironment ge = GraphicsEnvironment.getLocalGraphicsEnvironment();
        GraphicsDevice gd = ge.getDefaultScreenDevice();
        DisplayMode dm = gd.getDisplayMode();
        if (dm.getWidth() <= 0 || dm.getHeight() <= 0) {
            throw new IllegalStateException("Invalid display mode: " + dm.getWidth() + "x" + dm.getHeight());
        }
        Toolkit tk = Toolkit.getDefaultToolkit();
        Dimension screen = tk.getScreenSize();
        if (screen.width != dm.getWidth() || screen.height != dm.getHeight()) {
            throw new IllegalStateException("Screen size mismatch: " + screen + " vs " + dm.getWidth() + "x" + dm.getHeight());
        }
        return screen.width * 10000 + screen.height;
    }

    private static void showAwtCanvas(final CountDownLatch painted) {
        final Frame frame = new Frame("Ristretto AWT Test");
        frame.setLayout(new BorderLayout());
        Canvas canvas = new Canvas() {
            @Override
            public void paint(Graphics g) {
                int w = getWidth();
                int h = getHeight();
                Rectangle clip = g.getClipBounds();
                g.setColor(new Color(0x1E, 0x88, 0xE5));
                g.fillRect(0, 0, w, h);
                g.setColor(Color.YELLOW);
                g.fillRect(20, 20, 160, 80);
                g.setColor(Color.BLACK);
                g.drawString("Hello Ristretto AWT", 30, 60);
                if (w >= 100 && h >= 100 && (clip == null || (clip.width >= 100 && clip.height >= 100))) {
                    painted.countDown();
                }
            }
        };
        canvas.setPreferredSize(new Dimension(320, 200));
        frame.add(canvas, BorderLayout.CENTER);
        frame.pack();
        frame.setLocation(40, 40);
        frame.setVisible(true);
        canvas.repaint();
    }

    public static int openAwtCanvasAndPaint() throws Exception {
        final CountDownLatch painted = new CountDownLatch(1);
        EventQueue.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                showAwtCanvas(painted);
            }
        });
        // Wait off the event thread and allow for first-use font loading on busy runners.
        boolean ok = painted.await(60, TimeUnit.SECONDS);
        Toolkit.getDefaultToolkit().sync();
        Thread.sleep(50);
        if (!ok) {
            throw new IllegalStateException("AWT Canvas paint did not run in time");
        }
        return 1;
    }

    public static int[] openSwingWindow() throws Exception {
        clickCount.set(0);
        final AtomicReference<int[]> centerRef = new AtomicReference<>(new int[] { 0, 0 });
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                JFrame f = new JFrame("Ristretto Swing Test");
                f.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
                f.setLayout(new BorderLayout(8, 8));

                JButton btn = new JButton("Click Me");
                btn.setPreferredSize(new Dimension(240, 80));
                btn.addActionListener(new ActionListener() {
                    @Override
                    public void actionPerformed(ActionEvent e) {
                        int n = clickCount.incrementAndGet();
                        if (swingLabel != null) {
                            swingLabel.setText("Clicks: " + n);
                        }
                    }
                });

                JLabel lbl = new JLabel("Initial", SwingConstants.CENTER);
                JTextField tf = new JTextField(16);

                f.add(btn, BorderLayout.NORTH);
                f.add(lbl, BorderLayout.CENTER);
                f.add(tf, BorderLayout.SOUTH);
                f.setSize(320, 200);
                f.setLocation(60, 60);
                f.setVisible(true);

                swingFrame = f;
                swingButton = btn;
                swingLabel = lbl;
                swingField = tf;
            }
        });

        // Wait for EDT to process layout and initial paint
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                swingFrame.repaint();
                Point p = swingButton.getLocation();
                Container parent = swingButton.getParent();
                int rx = p.x;
                int ry = p.y;
                while (parent != null && !(parent instanceof Window)) {
                    Point pp = parent.getLocation();
                    rx += pp.x;
                    ry += pp.y;
                    parent = parent.getParent();
                }
                int cx = rx + swingButton.getWidth() / 2;
                int cy = ry + swingButton.getHeight() / 2;
                centerRef.set(new int[] { cx, cy });
            }
        });
        Thread.sleep(100);
        return centerRef.get();
    }

    public static int getClickCount() throws Exception {
        final AtomicInteger count = new AtomicInteger(0);
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                count.set(clickCount.get());
            }
        });
        return count.get();
    }

    public static void closeSwingWindow() throws Exception {
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                if (swingFrame != null) {
                    swingFrame.dispose();
                    swingFrame = null;
                }
            }
        });
    }

    public static int testSwingWidgetsAndRobot() throws Exception {
        final AtomicInteger renderedCount = new AtomicInteger(0);
        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                JFrame f = new JFrame("Widgets Showcase");
                JMenuBar mb = new JMenuBar();
                JMenu fileMenu = new JMenu("File");
                fileMenu.add(new JMenuItem("Open"));
                mb.add(fileMenu);
                f.setJMenuBar(mb);

                JTabbedPane tabs = new JTabbedPane();
                JPanel p1 = new JPanel(new FlowLayout());
                p1.add(new JCheckBox("Check", true));
                p1.add(new JRadioButton("Radio", true));
                p1.add(new JSlider(0, 100, 50));
                p1.add(new JProgressBar(0, 100));
                tabs.addTab("Controls", p1);

                String[] cols = { "Name", "Value" };
                Object[][] rows = { { "AWT", "OK" }, { "Swing", "OK" } };
                tabs.addTab("Table", new JScrollPane(new JTable(rows, cols)));
                tabs.addTab("Tree", new JScrollPane(new JTree()));

                f.add(tabs, BorderLayout.CENTER);
                f.setSize(420, 300);
                f.setLocation(10, 10);
                f.setVisible(true);

                // Also render into a BufferedImage to verify offscreen Swing painting
                BufferedImage img = new BufferedImage(420, 300, BufferedImage.TYPE_INT_ARGB);
                Graphics2D g2 = img.createGraphics();
                f.paint(g2);
                g2.dispose();
                int nonZero = 0;
                for (int y = 0; y < img.getHeight(); y++) {
                    for (int x = 0; x < img.getWidth(); x++) {
                        if ((img.getRGB(x, y) & 0x00FFFFFF) != 0) {
                            nonZero++;
                        }
                    }
                }
                renderedCount.set(nonZero);
                f.dispose();
            }
        });
        return renderedCount.get();
    }
}
