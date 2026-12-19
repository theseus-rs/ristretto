/*
 * SPDX-License-Identifier: MIT
 *
 * Copyright (c) Ristretto Contributors
 *
 * Licensed under the MIT License (GPL-2.0-compatible when compiled locally against JPC).
 */
package org.ristretto.jpc;

import java.awt.BorderLayout;
import java.awt.Color;
import java.awt.Dimension;
import java.awt.FlowLayout;
import java.awt.Font;
import java.awt.Graphics2D;
import java.awt.GridBagLayout;
import java.awt.event.ActionEvent;
import java.awt.event.ActionListener;
import java.awt.event.MouseAdapter;
import java.awt.event.MouseEvent;
import java.awt.event.WindowAdapter;
import java.awt.event.WindowEvent;
import java.awt.image.BufferedImage;
import java.io.File;
import java.util.Calendar;
import javax.imageio.ImageIO;
import javax.swing.BorderFactory;
import javax.swing.JButton;
import javax.swing.JFrame;
import javax.swing.JLabel;
import javax.swing.JPanel;
import javax.swing.SwingUtilities;
import javax.swing.WindowConstants;
import org.jpc.emulator.PC;
import org.jpc.emulator.pci.peripheral.DefaultVGACard;
import org.jpc.emulator.pci.peripheral.VGACard;
import org.jpc.emulator.peripheral.Keyboard;
import org.jpc.j2se.Option;
import org.jpc.j2se.PCMonitor;
import org.jpc.j2se.VirtualClock;

/**
 * Lightweight Swing launcher for booting modern Tiny Core Linux 16.2 (Linux 6.12.11) inside the
 * pure-Java JPC x86 PC emulator on Ristretto.
 */
public final class RistrettoJpcLinuxLauncher {
    private static final String DEFAULT_RAM_MB = "96";
    private static final String DEFAULT_CPU_LEVEL = "6";

    private final PC pc;
    private final DefaultVGACard vga;
    private final PCMonitor monitor;
    private final JFrame frame;
    private final JLabel statusLabel;
    private final JLabel speedLabel;
    private final JButton pauseButton;

    private volatile boolean running;
    private volatile boolean paused;
    private volatile long totalInstructions;
    private Thread execThread;
    private Thread displayThread;

    private static String[] configureAndBuildJpcArgs(String isoPath, String ramMb, String cpuLevel) {
        Option.parse(new String[] {
            "-ram", ramMb,
            "-cpulevel", cpuLevel,
            "-cdrom", isoPath,
            "-boot", "cdrom"
        });
        return new String[] { "-cdrom", isoPath, "-boot", "cdrom" };
    }

    private RistrettoJpcLinuxLauncher(String isoPath, String ramMb, String cpuLevel)
            throws Exception {
        String[] jpcArgs = configureAndBuildJpcArgs(isoPath, ramMb, cpuLevel);
        this.pc = new PC(new VirtualClock(), jpcArgs, Calendar.getInstance());
        this.vga = (DefaultVGACard) pc.getComponent(VGACard.class);
        this.monitor = new PCMonitor(pc);

        this.frame = new JFrame("JPC x86 — Tiny Core Linux 16.2 (Linux 6.12)");
        this.frame.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
        this.frame.addWindowListener(new WindowAdapter() {
            @Override
            public void windowClosed(WindowEvent e) {
                stop();
            }
        });

        JPanel toolbar = new JPanel(new BorderLayout(8, 0));
        toolbar.setBackground(new Color(0x1E293B));
        toolbar.setBorder(BorderFactory.createEmptyBorder(4, 8, 4, 8));

        JPanel leftControls = new JPanel(new FlowLayout(FlowLayout.LEFT, 6, 0));
        leftControls.setOpaque(false);

        this.pauseButton = makeToolbarButton("Pause");
        this.pauseButton.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                togglePause();
            }
        });
        leftControls.add(this.pauseButton);

        JButton resetBtn = makeToolbarButton("Reset");
        resetBtn.addActionListener(new ActionListener() {
            @Override
            public void actionPerformed(ActionEvent e) {
                resetMachine();
            }
        });
        leftControls.add(resetBtn);

        this.statusLabel = new JLabel("Booting Tiny Core Linux 16.2 (Linux 6.12.11)...");
        this.statusLabel.setForeground(new Color(0xE2E8F0));
        this.statusLabel.setFont(new Font(Font.SANS_SERIF, Font.PLAIN, 12));

        this.speedLabel = new JLabel("0.0 MHz");
        this.speedLabel.setForeground(new Color(0x94A3B8));
        this.speedLabel.setFont(new Font(Font.MONOSPACED, Font.PLAIN, 12));

        toolbar.add(leftControls, BorderLayout.WEST);
        toolbar.add(this.statusLabel, BorderLayout.CENTER);
        toolbar.add(this.speedLabel, BorderLayout.EAST);

        JPanel screenHost = new JPanel(new GridBagLayout());
        screenHost.setBackground(Color.BLACK);
        screenHost.add(this.monitor);

        this.monitor.addMouseListener(new MouseAdapter() {
            @Override
            public void mousePressed(MouseEvent e) {
                monitor.requestFocusInWindow();
            }
        });

        this.frame.getContentPane().setLayout(new BorderLayout());
        this.frame.getContentPane().add(toolbar, BorderLayout.NORTH);
        this.frame.getContentPane().add(screenHost, BorderLayout.CENTER);
        this.frame.setSize(736, 444);
        this.frame.setLocation(24, 20);
        this.frame.setVisible(true);
        this.monitor.requestFocusInWindow();
    }

    private static JButton makeToolbarButton(String label) {
        JButton btn = new JButton(label);
        btn.setFocusable(false);
        btn.setFont(new Font(Font.SANS_SERIF, Font.BOLD, 11));
        return btn;
    }

    private void setStatus(final String text) {
        SwingUtilities.invokeLater(new Runnable() {
            @Override
            public void run() {
                statusLabel.setText(text);
            }
        });
    }

    private void setSpeedText(final String text) {
        SwingUtilities.invokeLater(new Runnable() {
            @Override
            public void run() {
                speedLabel.setText(text);
            }
        });
    }

    private void togglePause() {
        paused = !paused;
        pauseButton.setText(paused ? "Resume" : "Pause");
        if (!paused) {
            monitor.requestFocusInWindow();
        }
    }

    private void resetMachine() {
        stop();
        pc.reset();
        paused = false;
        pauseButton.setText("Pause");
        setStatus("Resetting Tiny Core Linux 16.2...");
        start();
        monitor.requestFocusInWindow();
    }

    public synchronized void start() {
        if (running) {
            return;
        }
        running = true;

        execThread = new Thread(new Runnable() {
            @Override
            public void run() {
                pc.start();
                try {
                    long markTime = System.currentTimeMillis();
                    long markInstr = 0;
                    while (running) {
                        if (paused) {
                            try {
                                Thread.sleep(50);
                            } catch (InterruptedException ignored) {}
                            markTime = System.currentTimeMillis();
                            markInstr = totalInstructions;
                            continue;
                        }
                        int executed = pc.execute();
                        totalInstructions += executed;
                        long now = System.currentTimeMillis();
                        long dt = now - markTime;
                        if (dt >= 1000) {
                            long delta = totalInstructions - markInstr;
                            double mhz = (delta * 1000.0) / dt / 1_000_000.0;
                            setSpeedText(String.format("%.2f MHz", mhz));
                            markTime = now;
                            markInstr = totalInstructions;
                        }
                    }
                } finally {
                    pc.stop();
                }
            }
        }, "JPC Linux Execute");
        execThread.start();

        displayThread = new Thread(new Runnable() {
            @Override
            public void run() {
                int lastW = -1;
                int lastH = -1;
                boolean initialPaintDone = false;
                boolean readyShown = false;
                while (running) {
                    try {
                        Thread.sleep(100);
                    } catch (InterruptedException ignored) {}
                    if (!running) {
                        break;
                    }
                    vga.prepareUpdate();
                    vga.updateDisplay();
                    Dimension d = vga.getDisplaySize();
                    boolean sizeChanged = (d.width != lastW || d.height != lastH);
                    boolean dirty = (vga.getXMax() > vga.getXMin() && vga.getYMax() > vga.getYMin());
                    if (sizeChanged || dirty || !initialPaintDone) {
                        lastW = d.width;
                        lastH = d.height;
                        initialPaintDone = true;
                        monitor.repaint();
                    }
                    if (!readyShown) {
                        String screen = decodeScreen(pc.getScreenText());
                        if (isLinuxPromptReady(screen)) {
                            readyShown = true;
                            setStatus("Tiny Core Linux 16.2 ready — type uname -a, free -m, ls, or ps");
                        }
                    }
                }
            }
        }, "JPC Linux Display");
        displayThread.start();
    }

    public synchronized void stop() {
        running = false;
        if (execThread != null) {
            execThread.interrupt();
            try {
                execThread.join(2000);
            } catch (InterruptedException ignored) {}
            execThread = null;
        }
        if (displayThread != null) {
            displayThread.interrupt();
            try {
                displayThread.join(2000);
            } catch (InterruptedException ignored) {}
            displayThread = null;
        }
    }

    private static boolean isLinuxPromptReady(String screen) {
        return screen.contains("tc@box:~")
            || screen.contains("root@box")
            || screen.contains("/ #");
    }

    public static String decodeScreen(String raw) {
        StringBuilder sb = new StringBuilder(raw.length());
        for (int i = 0; i < raw.length(); i++) {
            char ch = raw.charAt(i);
            if (ch == '\n') {
                sb.append('\n');
            } else {
                int lo = ch & 0xFF;
                sb.append((lo >= 32 && lo < 127) ? (char) lo : ' ');
            }
        }
        return sb.toString();
    }

    private static void typeCommand(PC pc, Keyboard kbd, String cmd) {
        for (int i = 0; i < cmd.length(); i++) {
            char c = cmd.charAt(i);
            int sc = scancodeFor(c);
            if (sc == 0) {
                continue;
            }
            kbd.keyPressed((byte) sc);
            for (int k = 0; k < 60; k++) {
                pc.execute();
            }
            kbd.keyReleased((byte) sc);
            for (int k = 0; k < 60; k++) {
                pc.execute();
            }
        }
    }

    private static int scancodeFor(char c) {
        switch (c) {
            case 'a': return 0x1E;
            case 'b': return 0x30;
            case 'c': return 0x2E;
            case 'd': return 0x20;
            case 'e': return 0x12;
            case 'f': return 0x21;
            case 'g': return 0x22;
            case 'h': return 0x23;
            case 'i': return 0x17;
            case 'j': return 0x24;
            case 'k': return 0x25;
            case 'l': return 0x26;
            case 'm': return 0x32;
            case 'n': return 0x31;
            case 'o': return 0x18;
            case 'p': return 0x19;
            case 'q': return 0x10;
            case 'r': return 0x13;
            case 's': return 0x1F;
            case 't': return 0x14;
            case 'u': return 0x16;
            case 'v': return 0x2F;
            case 'w': return 0x11;
            case 'x': return 0x2D;
            case 'y': return 0x15;
            case 'z': return 0x2C;
            case '-': return 0x0C;
            case ' ': return 0x39;
            case '/': return 0x35;
            case '.': return 0x34;
            case '\n': return 0x1C;
            default: return 0;
        }
    }

    private static void saveScreenshot(DefaultVGACard vga, PCMonitor monitor, Dimension d, String path)
            throws Exception {
        monitor.setSize(d);
        BufferedImage img = new BufferedImage(d.width, d.height, BufferedImage.TYPE_INT_RGB);
        Graphics2D g2 = img.createGraphics();
        vga.paintPCMonitor(g2, monitor);
        g2.dispose();
        ImageIO.write(img, "png", new File(path));
    }

    private static int runHeadlessTest(
            String isoPath, String ramMb, String cpuLevel, String screenshotPath) throws Exception {
        long t0 = System.currentTimeMillis();
        long lastPoll = t0;
        String[] jpcArgs = configureAndBuildJpcArgs(isoPath, ramMb, cpuLevel);
        PC pc = new PC(new VirtualClock(), jpcArgs, Calendar.getInstance());
        DefaultVGACard vga = (DefaultVGACard) pc.getComponent(VGACard.class);
        Keyboard kbd = (Keyboard) pc.getComponent(Keyboard.class);
        PCMonitor monitor = new PCMonitor(pc);
        pc.start();

        int stage = 0;
        long promptAt = 0;
        long totalInstr = 0;
        long timeoutMs = 240_000L;
        boolean passed = false;

        for (int iter = 0; iter < 50_000_000; iter++) {
            totalInstr += pc.execute();
            if ((iter & 63) != 0) {
                continue;
            }
            long now = System.currentTimeMillis();
            if (now - lastPoll < 500) {
                continue;
            }
            lastPoll = now;
            vga.prepareUpdate();
            vga.updateDisplay();
            Dimension d = vga.getDisplaySize();
            String screen = decodeScreen(pc.getScreenText());

            if (stage == 0 && isLinuxPromptReady(screen)) {
                promptAt = now;
                stage = 1;
                System.out.println("Tiny Core Linux 16.2 shell prompt reached in "
                    + (now - t0) + "ms (instr=" + totalInstr + ")");
            } else if (stage == 1 && now - promptAt >= 2000) {
                stage = 2;
                typeCommand(pc, kbd, "uname -a\n");
            } else if (stage == 2 && screen.contains("Linux box 6.12.11-tinycore")) {
                System.out.println("Tiny Core Linux 6.12.11 verified via uname -a in "
                    + (now - t0) + "ms");
                if (screenshotPath != null) {
                    saveScreenshot(vga, monitor, d, screenshotPath);
                }
                passed = true;
                break;
            }

            if (now - t0 > timeoutMs) {
                System.err.println("Headless JPC Linux test timed out (stage=" + stage
                    + ", instr=" + totalInstr + ")");
                for (String line : screen.split("\n")) {
                    if (!line.trim().isEmpty()) {
                        System.err.println("  " + line.replaceAll("\\s+$", ""));
                    }
                }
                break;
            }
        }

        pc.stop();
        return passed ? 0 : 1;
    }

    public static void main(String[] args) throws Exception {
        String isoPath = null;
        String ramMb = DEFAULT_RAM_MB;
        String cpuLevel = DEFAULT_CPU_LEVEL;
        String screenshotPath = null;
        boolean headlessTest = false;

        for (int i = 0; i < args.length; i++) {
            String arg = args[i];
            if ("--iso".equals(arg) && i + 1 < args.length) {
                isoPath = args[++i];
            } else if ("--ram".equals(arg) && i + 1 < args.length) {
                ramMb = args[++i];
            } else if ("--cpulevel".equals(arg) && i + 1 < args.length) {
                cpuLevel = args[++i];
            } else if ("--headless-test".equals(arg)) {
                headlessTest = true;
            } else if ("--screenshot".equals(arg) && i + 1 < args.length) {
                screenshotPath = args[++i];
            }
        }

        if (isoPath == null || isoPath.isEmpty()) {
            throw new IllegalArgumentException("Missing required --iso <path> argument");
        }

        if (headlessTest) {
            System.exit(runHeadlessTest(isoPath, ramMb, cpuLevel, screenshotPath));
            return;
        }

        RistrettoJpcLinuxLauncher launcher =
            new RistrettoJpcLinuxLauncher(isoPath, ramMb, cpuLevel);
        launcher.start();
    }
}
