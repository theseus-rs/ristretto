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
import java.awt.Graphics;
import java.awt.Graphics2D;
import java.awt.GridBagLayout;
import java.awt.event.ActionEvent;
import java.awt.event.ActionListener;
import java.awt.event.MouseAdapter;
import java.awt.event.MouseEvent;
import java.awt.event.WindowAdapter;
import java.awt.event.WindowEvent;
import java.awt.image.BufferedImage;
import java.awt.image.DataBufferInt;
import java.awt.image.DirectColorModel;
import java.awt.image.Raster;
import java.awt.image.WritableRaster;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.Calendar;
import java.util.List;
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
import org.jpc.emulator.peripheral.AudioLayer;
import org.jpc.emulator.peripheral.Keyboard;
import org.jpc.j2se.Option;
import org.jpc.j2se.PCMonitor;
import org.jpc.j2se.VirtualClock;

/**
 * Lightweight Swing launcher for the pure-Java JPC x86 PC emulator running modern FreeDOS 1.4,
 * x86 Linux, or Shareware DOOM v1.9 on Ristretto (native Java 25+ and Browser Desktop WASM).
 */
public final class RistrettoJpcLauncher {
    private static final String FREEDOS14_FDA = "mem:resources/images/freedos14.img";
    private static final String FREEDOS14_HDA = "mem:resources/images/freedos-hda.img";
    private static final String LINUX_HDA = "mem:resources/images/linux.img";
    private static final String DOOM_FDA = "mem:resources/images/floppy.img";
    private static final String DOOM_HDA = "mem:resources/images/doom.img";
    // Deadline-paced VGA dirty-page polling at ~83 Hz (12 ms period) in graphics mode avoids
    // beat-frequency aliasing against DOOM's 35 Hz (28.57 ms) Mode X page flips while skipping
    // repaints whenever VGA memory is clean; text boot stays at 10 Hz.
    private static final long GRAPHICS_POLL_MS = 12L;
    private static final long TEXT_POLL_MS = 100L;

    public enum Mode {
        FREEDOS,
        LINUX,
        DOOM
    }

    private final Mode mode;
    private final PC pc;
    private final DefaultVGACard vga;
    private final Keyboard keyboard;
    private final PCMonitor monitor;
    private final JFrame frame;
    private final JLabel statusLabel;
    private final JLabel speedLabel;
    private final JButton pauseButton;

    private volatile boolean running;
    private volatile boolean paused;
    private volatile int doomStage;
    private volatile boolean doomRequested;
    private volatile long totalInstructions;
    private Thread execThread;
    private Thread displayThread;

    private static String extractResourceToDisk(String memSpec, File diskDir) throws IOException {
        if (memSpec == null || !memSpec.startsWith("mem:")) {
            return memSpec;
        }
        String resPath = memSpec.substring(4);
        String fileName = new File(resPath).getName();
        if (!diskDir.exists() && !diskDir.mkdirs()) {
            throw new IOException("Failed to create disk directory: " + diskDir);
        }
        File target = new File(diskDir, fileName);
        if (target.isFile() && target.length() > 0L) {
            return target.getAbsolutePath();
        }
        InputStream in = RistrettoJpcLauncher.class.getClassLoader().getResourceAsStream(resPath);
        if (in == null) {
            return memSpec;
        }
        File tmp = File.createTempFile("." + fileName + ".", ".tmp", diskDir);
        boolean moved = false;
        try {
            try (InputStream src = in; FileOutputStream out = new FileOutputStream(tmp)) {
                byte[] buf = new byte[65536];
                int n;
                while ((n = src.read(buf)) >= 0) {
                    if (n > 0) {
                        out.write(buf, 0, n);
                    }
                }
                out.getFD().sync();
            }
            if (tmp.renameTo(target)) {
                moved = true;
            } else if (target.isFile() && target.length() > 0L) {
                moved = true;
                tmp.delete();
            } else {
                throw new IOException("Failed to rename extracted disk image to " + target);
            }
        } finally {
            if (!moved) {
                tmp.delete();
            }
        }
        return target.getAbsolutePath();
    }

    private static String[] buildJpcArgs(
            Mode mode, String fda, String hda, String boot, boolean fileBackedDisks, File diskDir)
            throws IOException {
        String resolvedFda = fda;
        String resolvedHda = hda;
        String resolvedBoot = boot;

        if (mode == Mode.LINUX) {
            if (resolvedHda == null) {
                resolvedHda = LINUX_HDA;
            }
            if (resolvedBoot == null) {
                resolvedBoot = "hda";
            }
        } else if (mode == Mode.DOOM) {
            if (resolvedFda == null) {
                resolvedFda = DOOM_FDA;
            }
            if (resolvedHda == null) {
                resolvedHda = DOOM_HDA;
            }
            if (resolvedBoot == null) {
                resolvedBoot = "fda";
            }
        } else {
            if (resolvedFda == null) {
                resolvedFda = FREEDOS14_FDA;
            }
            if (resolvedHda == null) {
                resolvedHda = FREEDOS14_HDA;
            }
            if (resolvedBoot == null) {
                resolvedBoot = "fda";
            }
        }

        if (fileBackedDisks) {
            // Omitting the `mem:` prefix causes upstream JPC's `DriveSet` to open a
            // `FileBackedSeekableIODevice`, avoiding the ~32 MiB RAM copy of `doom.img`.
            File dir = (diskDir != null)
                ? diskDir
                : new File(System.getProperty("java.io.tmpdir", "/tmp"), "ristretto-jpc-disks");
            resolvedFda = extractResourceToDisk(resolvedFda, dir);
            resolvedHda = extractResourceToDisk(resolvedHda, dir);
        }

        List<String> list = new ArrayList<String>();
        if (resolvedFda != null && !resolvedFda.isEmpty()) {
            list.add("-fda");
            list.add(resolvedFda);
        }
        if (resolvedHda != null && !resolvedHda.isEmpty()) {
            list.add("-hda");
            list.add(resolvedHda);
        }
        if (resolvedBoot != null && !resolvedBoot.isEmpty()) {
            list.add("-boot");
            list.add(resolvedBoot);
        }
        return list.toArray(new String[list.size()]);
    }

    private static boolean isWasm() {
        String arch = System.getProperty("os.arch", "");
        return arch.startsWith("wasm");
    }

    private static boolean isPpc64() {
        String arch = System.getProperty("os.arch", "");
        return arch.equals("ppc64") || arch.equals("powerpc64");
    }

    private static boolean isMips() {
        String arch = System.getProperty("os.arch", "");
        return arch.startsWith("mips");
    }

    private static void configureSoundOptions(
            boolean soundEnabled, Integer ipsOverride, Integer audioRateOverride, Integer ramOverride) {
        List<String> opts = new ArrayList<String>();
        if (ramOverride != null && ramOverride.intValue() > 0) {
            opts.add("-ram");
            opts.add(String.valueOf(ramOverride.intValue()));
        }
        if (ipsOverride != null && ipsOverride.intValue() > 0) {
            opts.add("-ips");
            opts.add(String.valueOf(ipsOverride.intValue()));
        }
        if (soundEnabled) {
            opts.add("-sound");
            opts.add("-midi-device");
            opts.add("none");
            int rate = (audioRateOverride != null && audioRateOverride.intValue() > 0)
                ? audioRateOverride.intValue()
                : ((isWasm() || isPpc64() || isMips()) ? 22050 : 0);
            if (rate > 0) {
                // 22.05 kHz halves OPL3 FM synthesis and mixer work on WASM, PS3, and PS2
                // while preserving full DOOM Sound Blaster (11 kHz) and AdLib fidelity.
                String rateStr = String.valueOf(rate);
                opts.add("-mixer_rate");
                opts.add(rateStr);
                opts.add("-oplrate");
                opts.add(rateStr);
            }
            opts.add("-mixer_java-buffer");
            opts.add("17640");
        }
        Option.parse(opts.toArray(new String[opts.size()]));
    }

    private RistrettoJpcLauncher(
            Mode mode,
            String fda,
            String hda,
            String boot,
            boolean soundEnabled,
            Integer ipsOverride,
            Integer audioRateOverride,
            Integer ramOverride,
            boolean borderless,
            boolean fileBackedDisks,
            File diskDir)
            throws Exception {
        this.mode = mode;
        this.doomRequested = (mode == Mode.DOOM);
        this.doomStage = 0;

        configureSoundOptions(soundEnabled, ipsOverride, audioRateOverride, ramOverride);
        String[] jpcArgs = buildJpcArgs(mode, fda, hda, boot, fileBackedDisks, diskDir);
        this.pc = (ramOverride != null && ramOverride.intValue() > 0)
            ? new PC(new VirtualClock(), jpcArgs, ramOverride.intValue() * 1024 * 1024)
            : new PC(new VirtualClock(), jpcArgs, Calendar.getInstance());
        this.vga = (DefaultVGACard) pc.getComponent(VGACard.class);
        this.keyboard = (Keyboard) pc.getComponent(Keyboard.class);
        this.monitor = new PCMonitor(pc) {
            private final DirectColorModel rgbModel =
                new DirectColorModel(24, 0x00FF0000, 0x0000FF00, 0x000000FF);
            private final int[] rgbMasks = new int[] { 0x00FF0000, 0x0000FF00, 0x000000FF };
            private BufferedImage directImage;
            private int[] directPixels;
            private int directW = -1;
            private int directH = -1;

            @Override
            public void paint(Graphics g) {
                int[] pixels = vga.getDisplayBuffer();
                Dimension d = vga.getDisplaySize();
                Dimension s = getSize();
                if (pixels != null && d.width > 0 && d.height > 0
                        && s.width == d.width && s.height == d.height
                        && pixels.length >= d.width * d.height) {
                    if (pixels != directPixels || d.width != directW || d.height != directH) {
                        directPixels = pixels;
                        directW = d.width;
                        directH = d.height;
                        WritableRaster raster = Raster.createPackedRaster(
                            new DataBufferInt(pixels, pixels.length),
                            d.width, d.height, d.width, rgbMasks, null);
                        directImage = new BufferedImage(rgbModel, raster, false, null);
                    }
                    // Direct 1:1 blit avoids DefaultVGACard's bicubic TransformHelper path.
                    g.drawImage(directImage, 0, 0, null);
                    return;
                }
                super.paint(g);
            }
        };
        // DefaultVGACard already renders into a complete offscreen buffer; skip Swing's extra copy.
        this.monitor.setDoubleBuffered(false);
        if (isWasm() || isPpc64() || isMips() || borderless) {
            this.monitor.setMouseCaptureEnabled(false);
        }

        String title;
        String initialStatus;
        if (mode == Mode.LINUX) {
            title = "JPC x86 — Linux";
            initialStatus = "Booting x86 Linux...";
        } else if (mode == Mode.DOOM) {
            title = "JPC x86 — DOOM Shareware v1.9";
            initialStatus = "Booting FreeDOS -> C:\\DOOM\\DOOM.EXE...";
        } else {
            title = "JPC x86 — FreeDOS 1.4";
            initialStatus = "Booting FreeDOS 1.4...";
        }

        this.frame = new JFrame(title);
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

        if (mode == Mode.DOOM) {
            JButton doomBtn = makeToolbarButton("Launch DOOM");
            doomBtn.addActionListener(new ActionListener() {
                @Override
                public void actionPerformed(ActionEvent e) {
                    requestDoomLaunch();
                }
            });
            leftControls.add(doomBtn);
        }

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

        this.statusLabel = new JLabel(initialStatus);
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
        if (borderless) {
            this.frame.setUndecorated(true);
            this.frame.getContentPane().setBackground(Color.BLACK);
            this.frame.getContentPane().add(screenHost, BorderLayout.CENTER);
            this.frame.setSize(640, 400);
            this.frame.setLocation(0, 0);
        } else {
            this.frame.getContentPane().add(toolbar, BorderLayout.NORTH);
            this.frame.getContentPane().add(screenHost, BorderLayout.CENTER);
            this.frame.setSize(736, 444);
            this.frame.setLocation(24, 20);
        }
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
                frame.setTitle("JPC x86 Emulator — " + text);
            }
        });
    }

    private void requestDoomLaunch() {
        if (mode != Mode.DOOM) {
            return;
        }
        doomRequested = true;
        if (doomStage == 0) {
            String screen = decodeScreen(pc.getScreenText());
            if (screen.contains("C:\\DOOM>")) {
                doomStage = 3;
                typeCommand(pc, keyboard, "doom\n");
                setStatus("Launching DOOM v1.9 Shareware...");
            } else if (screen.contains("C:\\>")) {
                doomStage = 2;
                typeCommand(pc, keyboard, "doom\n");
                setStatus("Launching DOOM v1.9 Shareware...");
            } else if (screen.contains("A:\\>")) {
                doomStage = 1;
                typeCommand(pc, keyboard, "c:\n");
                setStatus("Switching to C:\\...");
            } else {
                setStatus("Waiting for DOS prompt to launch DOOM...");
            }
        }
        monitor.requestFocusInWindow();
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
        doomStage = 0;
        doomRequested = (mode == Mode.DOOM);
        paused = false;
        pauseButton.setText("Pause");
        setStatus("Resetting PC...");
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
                    if (Option.sound.value() && AudioLayer.line != null) {
                        try {
                            AudioLayer.line.close();
                        } catch (Exception ignored) {}
                    }
                }
            }
        }, "JPC Execute");
        execThread.start();

        displayThread = new Thread(new Runnable() {
            @Override
            public void run() {
                int lastW = -1;
                int lastH = -1;
                boolean initialPaintDone = false;
                boolean readyShown = false;
                boolean doomGraphicsShown = false;
                boolean graphicsMode = false;
                long nextPollNs = System.nanoTime();
                while (running) {
                    long periodNs = (graphicsMode ? GRAPHICS_POLL_MS : TEXT_POLL_MS) * 1_000_000L;
                    nextPollNs += periodNs;
                    long nowNs = System.nanoTime();
                    long remNs = nextPollNs - nowNs;
                    if (remNs > 0L) {
                        long sleepMs = remNs / 1_000_000L;
                        int sleepNs = (int) (remNs % 1_000_000L);
                        try {
                            Thread.sleep(sleepMs, sleepNs);
                        } catch (InterruptedException ignored) {}
                    } else if (remNs < -2L * periodNs) {
                        nextPollNs = nowNs;
                    }
                    if (!running) {
                        break;
                    }
                    vga.prepareUpdate();
                    vga.updateDisplay();
                    Dimension d = vga.getDisplaySize();
                    boolean sizeChanged = (d.width != lastW || d.height != lastH);
                    boolean dirty = (vga.getXMax() > vga.getXMin() && vga.getYMax() > vga.getYMin());
                    if (sizeChanged || !initialPaintDone) {
                        lastW = d.width;
                        lastH = d.height;
                        initialPaintDone = true;
                        monitor.repaint();
                    } else if (dirty) {
                        monitor.repaint(
                            vga.getXMin(),
                            vga.getYMin(),
                            vga.getXMax() - vga.getXMin(),
                            vga.getYMax() - vga.getYMin());
                    }

                    graphicsMode = doomGraphicsShown
                        || (d.width > 0 && d.height > 0 && d.width != 720);

                    if (mode == Mode.DOOM) {
                        if (!doomGraphicsShown && d.width == 640 && d.height == 400 && doomStage >= 2) {
                            doomGraphicsShown = true;
                            graphicsMode = true;
                            setStatus("DOOM v1.9 — Arrows: Move | Ctrl: Fire | Space: Open | Alt: Strafe");
                            System.out.println("DOOM VGA graphics active: " + d.width + "x" + d.height);
                        } else if (doomRequested && doomStage < 2) {
                            String screen = decodeScreen(pc.getScreenText());
                            if (doomStage == 0 && screen.contains("A:\\>")) {
                                doomStage = 1;
                                setStatus("FreeDOS ready — switching to C:\\...");
                                typeCommand(pc, keyboard, "c:\n");
                            } else if (doomStage == 1 && screen.contains("C:\\>")) {
                                doomStage = 2;
                                setStatus("Starting DOOM v1.9 Shareware...");
                                typeCommand(pc, keyboard, "doom\n");
                            }
                        }
                    } else if (!readyShown && mode == Mode.LINUX) {
                        String screen = decodeScreen(pc.getScreenText());
                        if (isLinuxPromptReady(screen)) {
                            readyShown = true;
                            setStatus("Linux ready — type ls, ps, df, or cat /proc/cpuinfo");
                        }
                    } else if (!readyShown && mode == Mode.FREEDOS) {
                        String screen = decodeScreen(pc.getScreenText());
                        if (screen.contains("A:\\>")) {
                            readyShown = true;
                            setStatus("FreeDOS 1.4 ready — type DIR, MEM, VER, or C:");
                        }
                    }
                }
            }
        }, "JPC Display Updater");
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
        return screen.contains("sh-2.")
            || screen.contains("bash-")
            || screen.contains("root@")
            || screen.contains("[root@")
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

    public static void typeCommand(PC pc, Keyboard kbd, String cmd) {
        for (int i = 0; i < cmd.length(); i++) {
            char c = cmd.charAt(i);
            if (c == ':') {
                kbd.keyPressed((byte) 0x2A);
                kbd.keyPressed((byte) 0x27);
                kbd.keyReleased((byte) 0x27);
                kbd.keyReleased((byte) 0x2A);
            } else if (c == '\\') {
                kbd.keyPressed((byte) 0x2B);
                kbd.keyReleased((byte) 0x2B);
            } else if (c == '-') {
                kbd.keyPressed((byte) 0x0C);
                kbd.keyReleased((byte) 0x0C);
            } else if (c == '/') {
                kbd.keyPressed((byte) 0x35);
                kbd.keyReleased((byte) 0x35);
            } else {
                String s = String.valueOf(c);
                pc.sendKeysDown(s);
                pc.sendKeysUp(s);
            }
        }
    }

    private static int runHeadlessTest(
            Mode mode,
            String fda,
            String hda,
            String boot,
            String screenshotPath,
            boolean soundEnabled,
            Integer ipsOverride,
            Integer audioRateOverride,
            Integer ramOverride,
            boolean fileBackedDisks,
            File diskDir)
            throws Exception {
        long t0 = System.currentTimeMillis();
        long lastPoll = t0;
        configureSoundOptions(soundEnabled, ipsOverride, audioRateOverride, ramOverride);
        String[] jpcArgs = buildJpcArgs(mode, fda, hda, boot, fileBackedDisks, diskDir);
        PC pc = (ramOverride != null && ramOverride.intValue() > 0)
            ? new PC(new VirtualClock(), jpcArgs, ramOverride.intValue() * 1024 * 1024)
            : new PC(new VirtualClock(), jpcArgs, Calendar.getInstance());
        DefaultVGACard vga = (DefaultVGACard) pc.getComponent(VGACard.class);
        Keyboard kbd = (Keyboard) pc.getComponent(Keyboard.class);
        PCMonitor monitor = new PCMonitor(pc);
        pc.start();

        int stage = 0;
        long totalInstr = 0;
        long defaultTimeoutMs = (mode == Mode.DOOM) ? 240_000L : 120_000L;
        long timeoutMs = Long.getLong("ristretto.jpc.headlessTimeoutMs", defaultTimeoutMs);
        String envTimeout = System.getenv("RISTRETTO_JPC_HEADLESS_TIMEOUT_SEC");
        if (envTimeout != null && !envTimeout.isEmpty()) {
            try {
                long sec = Long.parseLong(envTimeout.trim());
                if (sec >= 10) {
                    timeoutMs = sec * 1000L;
                }
            } catch (NumberFormatException ignored) {
            }
        }
        boolean passed = false;

        for (int iter = 0; iter < 2_000_000; iter++) {
            totalInstr += pc.execute();
            if ((iter & 31) != 0) {
                continue;
            }
            long now = System.currentTimeMillis();
            if (now - lastPoll < 250) {
                continue;
            }
            lastPoll = now;
            vga.prepareUpdate();
            vga.updateDisplay();
            Dimension d = vga.getDisplaySize();
            String screen = decodeScreen(pc.getScreenText());

            if (mode == Mode.LINUX) {
                if (stage == 0 && isLinuxPromptReady(screen)) {
                    System.out.println("Linux shell prompt reached in " + (now - t0)
                        + "ms (instr=" + totalInstr + ")");
                    stage = 1;
                    typeCommand(pc, kbd, "cat /proc/cpuinfo\n");
                } else if (stage == 1) {
                    int cmdIdx = screen.indexOf("cat /proc/cpuinfo");
                    if (cmdIdx >= 0 && screen.indexOf("cpu MHz", cmdIdx + 17) > cmdIdx) {
                        System.out.println("Linux /proc/cpuinfo verified in " + (now - t0) + "ms");
                        if (screenshotPath != null) {
                            saveScreenshot(vga, monitor, d, screenshotPath);
                        }
                        passed = true;
                        break;
                    }
                }
            } else if (mode == Mode.FREEDOS) {
                if (stage == 0 && screen.contains("A:\\>")) {
                    System.out.println("FreeDOS 1.4 prompt reached in " + (now - t0)
                        + "ms (instr=" + totalInstr + ")");
                    stage = 1;
                    typeCommand(pc, kbd, "ver\n");
                } else if (stage == 1) {
                    int cmdIdx = screen.indexOf("A:\\>ver");
                    if (cmdIdx >= 0 && screen.indexOf("FreeCom", cmdIdx + 7) > cmdIdx) {
                        System.out.println("FreeDOS 1.4 verified in " + (now - t0) + "ms");
                        if (screenshotPath != null) {
                            saveScreenshot(vga, monitor, d, screenshotPath);
                        }
                        passed = true;
                        break;
                    }
                }
            } else {
                if (stage == 0 && screen.contains("A:\\>")) {
                    System.out.println("FreeDOS prompt reached in " + (now - t0)
                        + "ms (instr=" + totalInstr + ")");
                    stage = 1;
                    typeCommand(pc, kbd, "c:\n");
                } else if (stage == 1 && screen.contains("C:\\>")) {
                    stage = 2;
                    System.out.println("Launching DOOM.BAT at " + (now - t0) + "ms...");
                    typeCommand(pc, kbd, "doom\n");
                } else if (stage == 2 && d.width == 640 && d.height == 400) {
                    long doomStartMs = System.currentTimeMillis();
                    long doomStartInstr = totalInstr;
                    long doomRenderUntil = doomStartMs + 5000;
                    while (System.currentTimeMillis() < doomRenderUntil) {
                        totalInstr += pc.execute();
                    }
                    long doomElapsedMs = Math.max(1L, System.currentTimeMillis() - doomStartMs);
                    long doomInstr = totalInstr - doomStartInstr;
                    double doomMhz = (doomInstr * 1000.0) / doomElapsedMs / 1_000_000.0;
                    System.out.printf("DOOM sustained speed: %.2f MHz (instr=%d, dt=%dms)%n",
                        doomMhz, doomInstr, doomElapsedMs);
                    vga.prepareUpdate();
                    vga.updateDisplay();
                    monitor.setSize(d);
                    BufferedImage img = new BufferedImage(d.width, d.height, BufferedImage.TYPE_INT_RGB);
                    Graphics2D g2 = img.createGraphics();
                    vga.paintPCMonitor(g2, monitor);
                    g2.dispose();
                    int nonBlack = 0;
                    for (int y = 0; y < d.height; y++) {
                        for (int x = 0; x < d.width; x++) {
                            if ((img.getRGB(x, y) & 0xFFFFFF) != 0) {
                                nonBlack++;
                            }
                        }
                    }
                    if (screenshotPath != null) {
                        javax.imageio.ImageIO.write(img, "png", new java.io.File(screenshotPath));
                    }
                    System.out.println("DOOM VGA frame rendered: " + d.width + "x" + d.height
                        + " (nonBlack=" + nonBlack + ") in " + (System.currentTimeMillis() - t0) + "ms");
                    passed = nonBlack > 50_000;
                    break;
                }
            }

            if (now - t0 > timeoutMs) {
                System.err.println("Headless JPC test timed out (mode=" + mode + ", stage=" + stage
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
        if (Option.sound.value() && AudioLayer.line != null) {
            try {
                AudioLayer.line.close();
            } catch (Exception ignored) {}
        }
        return passed ? 0 : 1;
    }

    private static void saveScreenshot(DefaultVGACard vga, PCMonitor monitor, Dimension d, String path)
            throws Exception {
        monitor.setSize(d);
        BufferedImage img = new BufferedImage(d.width, d.height, BufferedImage.TYPE_INT_RGB);
        Graphics2D g2 = img.createGraphics();
        vga.paintPCMonitor(g2, monitor);
        g2.dispose();
        javax.imageio.ImageIO.write(img, "png", new java.io.File(path));
    }

    public static void main(String[] args) throws Exception {
        Mode mode = Mode.DOOM;
        String fda = null;
        String hda = null;
        String boot = null;
        String screenshotPath = null;
        boolean headlessTest = false;
        Boolean borderlessOverride = null;
        Boolean fileBackedOverride = null;
        File diskDir = null;
        Boolean soundOverride = null;
        Integer ipsOverride = null;
        Integer audioRateOverride = null;
        Integer ramOverride = null;

        for (int i = 0; i < args.length; i++) {
            String arg = args[i];
            if ("--doom".equals(arg)) {
                mode = Mode.DOOM;
            } else if ("--linux".equals(arg)) {
                mode = Mode.LINUX;
            } else if ("--freedos".equals(arg)) {
                mode = Mode.FREEDOS;
            } else if ("--headless-test".equals(arg)) {
                headlessTest = true;
            } else if ("--borderless".equals(arg)) {
                borderlessOverride = Boolean.TRUE;
            } else if ("--windowed".equals(arg)) {
                borderlessOverride = Boolean.FALSE;
            } else if ("--file-backed-disks".equals(arg)) {
                fileBackedOverride = Boolean.TRUE;
            } else if ("--mem-disks".equals(arg)) {
                fileBackedOverride = Boolean.FALSE;
            } else if ("--disk-dir".equals(arg) && i + 1 < args.length) {
                diskDir = new File(args[++i]);
            } else if ("--sound".equals(arg) || "-sound".equals(arg)) {
                soundOverride = Boolean.TRUE;
            } else if ("--no-sound".equals(arg) || "--no-audio".equals(arg)) {
                soundOverride = Boolean.FALSE;
            } else if ("--ips".equals(arg) && i + 1 < args.length) {
                ipsOverride = Integer.valueOf(args[++i]);
            } else if ("--audio-rate".equals(arg) && i + 1 < args.length) {
                audioRateOverride = Integer.valueOf(args[++i]);
            } else if (("--ram".equals(arg) || "-ram".equals(arg)) && i + 1 < args.length) {
                int mib = Integer.parseInt(args[++i]);
                if (mib < 1 || mib > 1024) {
                    throw new IllegalArgumentException(
                        "Invalid " + arg + " value: " + mib + " (expected integer MiB in 1..1024)");
                }
                ramOverride = Integer.valueOf(mib);
            } else if ("--fda".equals(arg) && i + 1 < args.length) {
                fda = args[++i];
            } else if ("--hda".equals(arg) && i + 1 < args.length) {
                hda = args[++i];
            } else if ("--boot".equals(arg) && i + 1 < args.length) {
                boot = args[++i];
            } else if ("--screenshot".equals(arg) && i + 1 < args.length) {
                screenshotPath = args[++i];
            }
        }

        boolean soundEnabled = (soundOverride != null) ? soundOverride.booleanValue() : (mode == Mode.DOOM);
        boolean fileBackedDisks = (fileBackedOverride != null)
            ? fileBackedOverride.booleanValue()
            : (isPpc64() || isMips());
        boolean borderless = (borderlessOverride != null)
            ? borderlessOverride.booleanValue()
            : isMips();
        if (ramOverride == null && isMips()) {
            // 6 MiB guest x86 RAM runs Shareware DOOM v1.9 + DOS/4GW cleanly while saving 10 MiB
            // of Java heap compared to JPC's 16 MiB default on 32/128 MiB PS2 Linux.
            ramOverride = Integer.valueOf(6);
        }

        if (headlessTest) {
            System.exit(runHeadlessTest(
                mode, fda, hda, boot, screenshotPath, soundEnabled, ipsOverride,
                audioRateOverride, ramOverride, fileBackedDisks, diskDir));
            return;
        }

        RistrettoJpcLauncher launcher = new RistrettoJpcLauncher(
            mode, fda, hda, boot, soundEnabled, ipsOverride, audioRateOverride,
            ramOverride, borderless, fileBackedDisks, diskDir);
        launcher.start();
    }
}
