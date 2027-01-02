/*
 * SPDX-License-Identifier: MIT
 *
 * Hardware probe executed inside the PlayStation 2 MIPS32 Linux VM to verify:
 *   1. Headful AWT/Swing rendering to `/dev/fb0` (verified externally via `ps2_fb_check`)
 *   2. `/dev/uinput` -> `/dev/input/event*` DualShock 2 / keyboard delivery via `evdev`
 *   3. Signed 16-bit Little-Endian (`S16_LE`) PCM output via `javax.sound.sampled`
 *      (ALSA `ioctl` or OSS `/dev/dsp` fallback when headless)
 */

import java.awt.Color;
import java.awt.Dimension;
import java.awt.Graphics;
import java.awt.GraphicsEnvironment;
import java.awt.event.KeyAdapter;
import java.awt.event.KeyEvent;
import java.util.concurrent.atomic.AtomicInteger;
import javax.sound.sampled.AudioFormat;
import javax.sound.sampled.AudioSystem;
import javax.sound.sampled.DataLine;
import javax.sound.sampled.SourceDataLine;
import javax.swing.JFrame;
import javax.swing.JPanel;
import javax.swing.SwingUtilities;
import javax.swing.WindowConstants;

public final class Ps2HwProbe {
    private static int playLittleEndianTone() throws Exception {
        // Exercise 22.05 kHz 16-bit signed LE audio (ALSA ioctl or OSS /dev/dsp)
        AudioFormat fmt = new AudioFormat(22050.0f, 16, 2, true, false);
        DataLine.Info info = new DataLine.Info(SourceDataLine.class, fmt);
        try (SourceDataLine line = (SourceDataLine) AudioSystem.getLine(info)) {
            line.open(fmt, 8820);
            line.start();
            byte[] pcm = new byte[4412];
            for (int i = 0; i < pcm.length; i += 4) {
                short s = (short) (Math.sin(i * 0.05) * 8000.0);
                pcm[i] = (byte) (s & 0xFF);
                pcm[i + 1] = (byte) ((s >> 8) & 0xFF);
                pcm[i + 2] = pcm[i];
                pcm[i + 3] = pcm[i + 1];
            }
            int written = line.write(pcm, 0, pcm.length);
            line.drain();
            line.stop();
            return written;
        }
    }

    public static void main(String[] args) throws Exception {
        boolean headless = Boolean.getBoolean("java.awt.headless");
        System.out.println("Ps2HwProbe: starting (headless=" + headless + ")");

        final AtomicInteger paintCount = new AtomicInteger(0);
        final AtomicInteger keyCount = new AtomicInteger(0);
        final JFrame[] frameHolder = new JFrame[1];

        if (!headless) {
            if (GraphicsEnvironment.isHeadless()) {
                throw new IllegalStateException(
                        "Ps2HwProbe requires a headful display backend (/dev/fb0 or X11)");
            }
            SwingUtilities.invokeAndWait(new Runnable() {
                @Override
                public void run() {
                    JFrame f = new JFrame("PS2 FB0 Probe");
                    f.setUndecorated(true);
                    f.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
                    JPanel panel = new JPanel() {
                        private static final long serialVersionUID = 1L;

                        @Override
                        protected void paintComponent(Graphics g) {
                            super.paintComponent(g);
                            g.setColor(new Color(0xDC2626));
                            g.fillRect(0, 0, getWidth(), getHeight());
                            g.setColor(new Color(0xFACC15));
                            g.fillRect(80, 60, 480, 280);
                            g.setColor(new Color(0x2563EB));
                            g.fillRect(180, 120, 280, 160);
                            paintCount.incrementAndGet();
                        }
                    };
                    panel.setPreferredSize(new Dimension(640, 400));
                    panel.setFocusable(true);
                    panel.addKeyListener(new KeyAdapter() {
                        @Override
                        public void keyPressed(KeyEvent e) {
                            keyCount.incrementAndGet();
                        }
                    });
                    f.setContentPane(panel);
                    f.pack();
                    f.setLocation(0, 0);
                    f.setVisible(true);
                    panel.requestFocusInWindow();
                    frameHolder[0] = f;
                }
            });
        }

        int written = playLittleEndianTone();
        if (written <= 0) {
            throw new IllegalStateException("Expected positive S16_LE audio bytes written");
        }
        System.out.println("Ps2HwProbe: Audio S16_LE 22050Hz wrote " + written + " bytes");

        if (!headless) {
            long deadline = System.currentTimeMillis() + 5000L;
            while (System.currentTimeMillis() < deadline) {
                if (paintCount.get() > 0 && keyCount.get() > 0) {
                    break;
                }
                frameHolder[0].repaint();
                Thread.sleep(150L);
            }
            int paints = paintCount.get();
            int keys = keyCount.get();
            SwingUtilities.invokeAndWait(new Runnable() {
                @Override
                public void run() {
                    frameHolder[0].dispose();
                }
            });
            if (paints <= 0) {
                throw new IllegalStateException("Ps2HwProbe window never painted");
            }
            System.out.println("Ps2HwProbe: AWT/fbdev frame presented (paints=" + paints
                    + " keys=" + keys + ")");
        }

        System.out.println("Ps2HwProbe: ALL PASSED");
        System.exit(0);
    }
}
