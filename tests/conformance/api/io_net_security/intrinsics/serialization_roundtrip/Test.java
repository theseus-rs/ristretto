import java.io.*;
public class Test {
    static class Node implements Serializable {
        private static final long serialVersionUID = 1L;
        String name;
        Node next;
        transient int ephemeral = 99;
        Node(String n) { this.name = n; }
    }
    public static void main(String[] args) throws Exception {
        Node a = new Node("a"), b = new Node("b");
        a.next = b; b.next = a; // cycle!
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) { oos.writeObject(a); }
        Node ra;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            ra = (Node) ois.readObject();
        }
        if (!"a".equals(ra.name) || !"b".equals(ra.next.name) || ra.next.next != ra || ra.ephemeral != 0) {
            throw new AssertionError("serialization cycle/transient");
        }
        System.out.println("API.STDLIB.SERIALIZATION_ROUNDTRIP passed");
    }
}
