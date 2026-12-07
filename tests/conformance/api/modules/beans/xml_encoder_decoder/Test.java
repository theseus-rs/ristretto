import java.beans.EventHandler;
import java.beans.Expression;
import java.beans.XMLDecoder;
import java.beans.XMLEncoder;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

public class Test {
    public static class RecordItem {
        private String title;
        private List<Integer> scores = new ArrayList<Integer>();

        public RecordItem() {}
        public RecordItem(String title, List<Integer> scores) {
            this.title = title;
            this.scores = scores;
        }
        public String getTitle() { return title; }
        public void setTitle(String title) { this.title = title; }
        public List<Integer> getScores() { return scores; }
        public void setScores(List<Integer> scores) { this.scores = scores; }
    }

    public static class Receiver {
        public String captured = "";
        public void mark() { captured = "invoked"; }
    }

    public static void main(String[] args) throws Exception {
        RecordItem orig = new RecordItem("report", new ArrayList<Integer>(Arrays.asList(10, 20, 30)));
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (XMLEncoder enc = new XMLEncoder(baos)) {
            enc.writeObject(orig);
        }
        RecordItem decoded;
        try (XMLDecoder dec = new XMLDecoder(new ByteArrayInputStream(baos.toByteArray()))) {
            decoded = (RecordItem) dec.readObject();
        }
        System.out.println("DECODED:" + decoded.getTitle() + "|" + decoded.getScores());

        Expression expr = new Expression(decoded, "getTitle", new Object[0]);
        System.out.println("EXPR:" + expr.getValue());

        Receiver recv = new Receiver();
        Runnable handler = EventHandler.create(Runnable.class, recv, "mark");
        handler.run();
        System.out.println("HANDLER:" + recv.captured);
    }
}
