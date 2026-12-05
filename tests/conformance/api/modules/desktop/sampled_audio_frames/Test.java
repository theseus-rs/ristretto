import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.util.Arrays;
import javax.sound.sampled.*;

public class Test {
    private static final AudioFormat PCM = new AudioFormat(8000, 16, 2, true, false);

    private static void fileRoundTrip(AudioFileFormat.Type type) throws Exception {
        byte[] samples = {0, -128, -1, 127, 4, 3, 2, 1, -1, -1, 0, 0};
        int frames = samples.length / PCM.getFrameSize();
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (AudioInputStream input = new AudioInputStream(new ByteArrayInputStream(samples), PCM, frames)) {
            if (AudioSystem.write(input, type, bytes) != bytes.size()) throw new AssertionError("file length");
        }
        byte[] encoded = bytes.toByteArray();
        AudioFileFormat header = AudioSystem.getAudioFileFormat(new ByteArrayInputStream(encoded));
        if (!type.equals(header.getType()) || header.getFrameLength() != frames) {
            throw new AssertionError("audio file header " + header);
        }
        try (AudioInputStream decoded = AudioSystem.getAudioInputStream(new ByteArrayInputStream(encoded));
             AudioInputStream converted = AudioSystem.getAudioInputStream(PCM, decoded)) {
            byte[] actual = new byte[samples.length];
            new DataInputStream(converted).readFully(actual);
            if (!Arrays.equals(samples, actual) || converted.read(new byte[PCM.getFrameSize()]) != -1) {
                throw new AssertionError("PCM round trip " + type);
            }
        }
    }

    private static void checkPlayback() throws Exception {
        DataLine.Info info = new DataLine.Info(SourceDataLine.class, PCM);
        for (Mixer.Info provider : AudioSystem.getMixerInfo()) {
            Mixer mixer = AudioSystem.getMixer(provider);
            if (!mixer.isLineSupported(info)) continue;
            SourceDataLine line;
            try {
                line = (SourceDataLine) mixer.getLine(info);
                line.open(PCM, 1024);
            } catch (LineUnavailableException unavailable) {
                continue;
            }
            try {
                if (!line.isOpen() || !PCM.matches(line.getFormat())) throw new AssertionError("line format");
                byte[] silence = new byte[PCM.getFrameSize()];
                line.start();
                if (line.write(silence, 0, silence.length) != silence.length) throw new AssertionError("frame write");
                line.stop();
                line.flush();
            } finally {
                line.close();
            }
            if (line.isOpen()) throw new AssertionError("line still open");
            break;
        }
    }

    public static void main(String[] args) throws Exception {
        fileRoundTrip(AudioFileFormat.Type.WAVE);
        fileRoundTrip(AudioFileFormat.Type.AIFF);
        checkPlayback();
        System.out.println("Sampled audio frames passed");
    }
}
