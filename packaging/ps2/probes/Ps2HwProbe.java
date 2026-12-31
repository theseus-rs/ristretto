import java.awt.Color;
import java.awt.Graphics;
import javax.sound.sampled.AudioFormat;
import javax.sound.sampled.AudioSystem;
import javax.sound.sampled.DataLine;
import javax.sound.sampled.SourceDataLine;
import javax.swing.JFrame;
import javax.swing.JPanel;

public final class Ps2HwProbe {
    public static void main(String[] args) throws Exception {
        boolean headless = Boolean.getBoolean("java.awt.headless");
        System.out.println("Ps2HwProbe: starting (headless=" + headless + ")");
        if (!headless) {
            JFrame f = new JFrame("PS2 FB0 Probe");
            f.setUndecorated(true);
            f.setSize(640, 400);
            f.setLocation(0, 0);
            f.setContentPane(new JPanel() {
                @Override
                protected void paintComponent(Graphics g) {
                    g.setColor(new Color(0xDC2626));
                    g.fillRect(0, 0, getWidth(), getHeight());
                    g.setColor(new Color(0xFACC15));
                    g.fillRect(80, 60, 480, 280);
                    g.setColor(new Color(0x2563EB));
                    g.fillRect(180, 120, 280, 160);
                }
            });
            f.setVisible(true);
            Thread.sleep(600);
            f.dispose();
            System.out.println("Ps2HwProbe: AWT/fbdev frame presented");
        }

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
            System.out.println("Ps2HwProbe: Audio S16_LE 22050Hz wrote " + written + " bytes");
        }
        System.out.println("Ps2HwProbe: ALL PASSED");
        System.exit(0);
    }
}
