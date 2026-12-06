import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InvalidClassException;
import java.io.ObjectInputFilter;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.io.Serializable;

public class Test {
    static final class AllowedBox implements Serializable {
        private static final long serialVersionUID = 1L;
        final String msg;
        AllowedBox(String msg) { this.msg = msg; }
    }

    static final class BlockedBox implements Serializable {
        private static final long serialVersionUID = 1L;
        final int code;
        BlockedBox(int code) { this.code = code; }
    }

    private static byte[] serialize(Object obj) throws Exception {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(obj);
        }
        return baos.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        ObjectInputFilter filter = ObjectInputFilter.Config.createFilter("maxarray=4;Test$AllowedBox;java.lang.String;!*");

        byte[] okBytes = serialize(new AllowedBox("safe"));
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(okBytes))) {
            ois.setObjectInputFilter(filter);
            AllowedBox box = (AllowedBox) ois.readObject();
            System.out.println("ALLOWED:" + box.msg);
        }

        byte[] blockedBytes = serialize(new BlockedBox(7));
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(blockedBytes))) {
            ois.setObjectInputFilter(filter);
            ois.readObject();
            System.out.println("BLOCKED:UNEXPECTED_OK");
        } catch (InvalidClassException e) {
            System.out.println("BLOCKED:InvalidClassException");
        }

        byte[] bigArrayBytes = serialize(new int[10]);
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(bigArrayBytes))) {
            ois.setObjectInputFilter(filter);
            ois.readObject();
            System.out.println("BIG_ARRAY:UNEXPECTED_OK");
        } catch (InvalidClassException e) {
            System.out.println("BIG_ARRAY:InvalidClassException");
        }
    }
}
