import java.io.*;
import java.util.function.IntSupplier;
public class Test {
    interface SerSupplier extends IntSupplier, Serializable {}
    public static void main(String[] args) throws Exception {
        int captured = 77;
        SerSupplier fn = () -> captured + 1;
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) { oos.writeObject(fn); }
        SerSupplier restored;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            restored = (SerSupplier) ois.readObject();
        }
        if (restored.getAsInt() != 78) throw new AssertionError("deserialized lambda: " + restored.getAsInt());
        System.out.println("JLS.15.27.INTERSECTION_SERIALIZABLE passed");
    }
}
