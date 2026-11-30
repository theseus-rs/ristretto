import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;

public class Test {
    static class Loader extends ClassLoader {
        Loader() { super(null); }

        Class<?> load(byte[] bytes) {
            Class<?> type = defineClass(null, bytes, 0, bytes.length);
            resolveClass(type);
            return type;
        }
    }

    private static byte[] classBytes(int constants) throws Exception {
        ByteArrayOutputStream buffer = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(buffer);
        out.writeInt(0xcafebabe);
        out.writeShort(0);
        out.writeShort(52);
        out.writeShort(5 + constants);
        out.writeByte(1); out.writeUTF("Generated00000000");
        out.writeByte(7); out.writeShort(1);
        out.writeByte(1); out.writeUTF("java/lang/Object");
        out.writeByte(7); out.writeShort(3);
        for (int i = 0; i < constants; i++) {
            out.writeByte(3); out.writeInt(i);
        }
        out.writeShort(0x21); // ACC_PUBLIC | ACC_SUPER
        out.writeShort(2); out.writeShort(4);
        out.writeShort(0); out.writeShort(0); out.writeShort(0); out.writeShort(0);
        return buffer.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        byte[] bytes = classBytes(8192);
        Loader loader = new Loader();
        boolean threw = false;
        try {
            for (int i = 0; i < 1000; i++) {
                for (int digit = 0; digit < 8; digit++) {
                    int nibble = (i >>> (digit * 4)) & 15;
                    bytes[29 - digit] = (byte) (nibble < 10 ? '0' + nibble : 'a' + nibble - 10);
                }
                loader.load(bytes);
            }
        } catch (OutOfMemoryError expected) {
            threw = true;
        } finally {
            loader = null;
        }
        if (!threw) throw new AssertionError("defined 1000 constant pools without OutOfMemoryError");
        System.out.println("JVMS.2.5.5.ALLOCATION passed");
    }
}
