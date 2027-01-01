/*
 * SPDX-License-Identifier: MIT
 *
 * Hardware probe executed inside the 256 MiB / 64 KiB-page PPC64BE Linux VM to verify:
 *   1. Headful AWT/Swing rendering to `/dev/fb0` (verified externally via `ps3_fb_check`)
 *   2. `/dev/uinput` -> `/dev/input/event*` keyboard/gamepad delivery via `evdev`
 *   3. Signed 16-bit Big-Endian (`S16_BE`) PCM output via `javax.sound.sampled` / ALSA ioctl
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
import javax.sound.sampled.SourceDataLine;
import javax.swing.JFrame;
import javax.swing.JPanel;
import javax.swing.SwingUtilities;
import javax.swing.WindowConstants;

public final class Ps3HwProbe {
    private static int playBigEndianTone() throws Exception {
        final float sampleRate = 22050.0f;
        final int channels = 2;
        final int frames = 3300; // ~150 ms
        // Signed 16-bit stereo Big-Endian PCM (`S16_BE`), matching PS3 `snd_ps3` and `snd-aloop`.
        AudioFormat fmt = new AudioFormat(sampleRate, 16, channels, true, true);
        SourceDataLine line = AudioSystem.getSourceDataLine(fmt);
        byte[] pcm = new byte[frames * channels * 2];
        for (int i = 0; i < frames; i++) {
            double angle = (2.0 * Math.PI * 440.0 * i) / sampleRate;
            short sample = (short) (Math.sin(angle) * 12000.0);
            int off = i * 4;
            pcm[off] = (byte) ((sample >> 8) & 0xFF);
            pcm[off + 1] = (byte) (sample & 0xFF);
            pcm[off + 2] = (byte) ((sample >> 8) & 0xFF);
            pcm[off + 3] = (byte) (sample & 0xFF);
        }
        line.open(fmt, 8192);
        line.start();
        int written;
        try {
            written = line.write(pcm, 0, pcm.length);
            line.drain();
        } finally {
            line.stop();
            line.close();
        }
        return written;
    }

    public static void main(String[] args) throws Exception {
        if (GraphicsEnvironment.isHeadless()) {
            throw new IllegalStateException(
                    "Ps3HwProbe requires a headful display backend (/dev/fb0 or X11)");
        }

        final AtomicInteger paintCount = new AtomicInteger(0);
        final AtomicInteger keyCount = new AtomicInteger(0);
        final JFrame[] frameHolder = new JFrame[1];

        SwingUtilities.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                JFrame frame = new JFrame("PS3 Hardware Probe");
                frame.setUndecorated(true);
                frame.setDefaultCloseOperation(WindowConstants.DISPOSE_ON_CLOSE);
                JPanel panel = new JPanel() {
                    @Override
                    protected void paintComponent(Graphics g) {
                        super.paintComponent(g);
                        int w = getWidth();
                        int h = getHeight();
                        Color[] bars = new Color[] {
                            new Color(0xE11D48),
                            new Color(0x22C55E),
                            new Color(0x2563EB),
                            new Color(0xEAB308),
                            new Color(0x06B6D4)
                        };
                        int barW = Math.max(1, w / bars.length);
                        for (int i = 0; i < bars.length; i++) {
                            g.setColor(bars[i]);
                            g.fillRect(i * barW, 0, barW + 1, h);
                        }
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
                frame.getContentPane().add(panel);
                frame.pack();
                frame.setLocation(0, 0);
                frame.setVisible(true);
                panel.requestFocusInWindow();
                frameHolder[0] = frame;
            }
        });

        int audioBytes = playBigEndianTone();
        if (audioBytes <= 0) {
            throw new IllegalStateException("Expected positive S16_BE audio bytes written");
        }

        // Allow framebuffer flushes and uinput/evdev events to arrive before teardown.
        long deadline = System.currentTimeMillis() + 3000L;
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
            throw new IllegalStateException("Ps3HwProbe window never painted");
        }
        System.out.println("Ps3HwProbe: paints=" + paints + " keys=" + keys
                + " audioBytes=" + audioBytes);
        System.exit(0);
    }
}
