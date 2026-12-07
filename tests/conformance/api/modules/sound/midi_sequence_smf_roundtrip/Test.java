import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import javax.sound.midi.MetaMessage;
import javax.sound.midi.MidiEvent;
import javax.sound.midi.MidiSystem;
import javax.sound.midi.Sequence;
import javax.sound.midi.ShortMessage;
import javax.sound.midi.Track;

public class Test {
    public static void main(String[] args) throws Exception {
        Sequence seq = new Sequence(Sequence.PPQ, 480);
        Track track = seq.createTrack();
        ShortMessage on = new ShortMessage(ShortMessage.NOTE_ON, 0, 60, 100);
        ShortMessage off = new ShortMessage(ShortMessage.NOTE_OFF, 0, 60, 0);
        MetaMessage text = new MetaMessage(0x01, "melody".getBytes("UTF-8"), 6);
        track.add(new MidiEvent(text, 0));
        track.add(new MidiEvent(on, 0));
        track.add(new MidiEvent(off, 480));

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        MidiSystem.write(seq, 1, baos);
        byte[] smf = baos.toByteArray();

        Sequence read = MidiSystem.getSequence(new ByteArrayInputStream(smf));
        Track rTrack = read.getTracks()[0];
        System.out.println("RES:" + read.getResolution()
                + "|TRACKS:" + read.getTracks().length
                + "|TICK_LEN:" + read.getTickLength()
                + "|EVENTS_GE_3:" + (rTrack.size() >= 3));
    }
}
