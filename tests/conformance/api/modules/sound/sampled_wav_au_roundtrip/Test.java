import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.util.Arrays;
import javax.sound.sampled.AudioFileFormat;
import javax.sound.sampled.AudioFormat;
import javax.sound.sampled.AudioInputStream;
import javax.sound.sampled.AudioSystem;

public class Test {
    private static void roundTrip(AudioFileFormat.Type type, byte[] pcm, AudioFormat fmt) throws Exception {
        AudioInputStream src = new AudioInputStream(
                new ByteArrayInputStream(pcm), fmt, pcm.length / fmt.getFrameSize());
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        int written = AudioSystem.write(src, type, out);
        byte[] encoded = out.toByteArray();

        AudioFileFormat detected = AudioSystem.getAudioFileFormat(new ByteArrayInputStream(encoded));
        AudioInputStream dec = AudioSystem.getAudioInputStream(new ByteArrayInputStream(encoded));
        byte[] decoded = new byte[pcm.length];
        int total = 0;
        int n;
        while (total < decoded.length && (n = dec.read(decoded, total, decoded.length - total)) != -1) {
            total += n;
        }
        System.out.println(type.getExtension()
                + "|WRITTEN:" + (written > pcm.length)
                + "|TYPE:" + detected.getType().getExtension()
                + "|RATE:" + (int) detected.getFormat().getSampleRate()
                + "|EQ:" + (total == pcm.length && Arrays.equals(pcm, decoded)));
    }

    public static void main(String[] args) throws Exception {
        byte[] pcm = new byte[128];
        for (int i = 0; i < pcm.length; i++) {
            pcm[i] = (byte) ((i * 19) & 0xFF);
        }
        AudioFormat fmtLe = new AudioFormat(8000.0f, 16, 1, true, false);
        AudioFormat fmtBe = new AudioFormat(8000.0f, 16, 1, true, true);
        roundTrip(AudioFileFormat.Type.WAVE, pcm, fmtLe);
        roundTrip(AudioFileFormat.Type.AU, pcm, fmtBe);
    }
}
