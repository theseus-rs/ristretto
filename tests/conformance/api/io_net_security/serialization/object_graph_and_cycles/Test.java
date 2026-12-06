import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.io.Serializable;

public class Test {
    enum Mode { ALPHA, BETA }

    static final class Node implements Serializable {
        private static final long serialVersionUID = 1L;
        final String label;
        Node next;
        transient int ephemeral;
        final Mode mode;

        Node(String label, int ephemeral, Mode mode) {
            this.label = label;
            this.ephemeral = ephemeral;
            this.mode = mode;
        }
    }

    public static void main(String[] args) throws Exception {
        Node a = new Node("A", 123, Mode.ALPHA);
        Node b = new Node("B", 456, Mode.BETA);
        a.next = b;
        b.next = a; // cycle

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(a);
            oos.writeObject(b); // shared reference with a.next
        }

        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            Node ra = (Node) ois.readObject();
            Node rb = (Node) ois.readObject();
            System.out.println("CYCLE:" + (ra.next == rb && rb.next == ra));
            System.out.println("LABELS:" + ra.label + "," + rb.label);
            System.out.println("TRANSIENT:" + ra.ephemeral + "," + rb.ephemeral);
            System.out.println("ENUM_ID:" + (ra.mode == Mode.ALPHA && rb.mode == Mode.BETA));
        }
    }
}
