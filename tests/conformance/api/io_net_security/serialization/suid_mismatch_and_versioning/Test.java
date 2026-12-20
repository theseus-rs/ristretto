import java.io.*;
import java.util.Arrays;

public class Test {
    static class ExplicitVersioned implements Serializable {
        private static final long serialVersionUID = 0x1122334455667788L;
        int x;
        String label;
        ExplicitVersioned(int x, String label) {
            this.x = x;
            this.label = label;
        }
    }

    static class ImplicitVersioned implements Serializable {
        int a;
        long b;
        String c;
    }

    static class NotSer {
        int v;
    }

    private static byte[] serialize(Object obj) throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(obj);
        }
        return baos.toByteArray();
    }

    private static int findSequence(byte[] haystack, byte[] needle) {
        outer:
        for (int i = 0; i <= haystack.length - needle.length; i++) {
            for (int j = 0; j < needle.length; j++) {
                if (haystack[i + j] != needle[j]) continue outer;
            }
            return i;
        }
        return -1;
    }

    public static void main(String[] args) throws Exception {
        ObjectStreamClass oscExp = ObjectStreamClass.lookup(ExplicitVersioned.class);
        ObjectStreamClass oscImp = ObjectStreamClass.lookup(ImplicitVersioned.class);
        ObjectStreamClass oscNon = ObjectStreamClass.lookup(NotSer.class);
        ObjectStreamClass oscAny = ObjectStreamClass.lookupAny(NotSer.class);

        System.out.println("EXP_SUID:" + Long.toHexString(oscExp.getSerialVersionUID()));
        System.out.println("IMP_SUID_NONZERO:" + (oscImp.getSerialVersionUID() != 0L));
        System.out.println("IMP_FIELDS:" + Arrays.toString(oscImp.getFields()));
        System.out.println("NON_SER_LOOKUP:" + (oscNon == null) + ":" + (oscAny != null && oscAny.getSerialVersionUID() == 0L));

        byte[] data = serialize(new ExplicitVersioned(42, "hello"));
        // Normal round-trip succeeds
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(data))) {
            ExplicitVersioned ok = (ExplicitVersioned) ois.readObject();
            System.out.println("OK:" + ok.x + ":" + ok.label);
        }

        // Patch the 8-byte serialVersionUID in the stream to trigger InvalidClassException
        byte[] suidBytes = new byte[] { 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, (byte) 0x88 };
        int pos = findSequence(data, suidBytes);
        System.out.println("SUID_FOUND:" + (pos > 0));
        byte[] mutated = Arrays.copyOf(data, data.length);
        mutated[pos + 7] ^= 0x01;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(mutated))) {
            ois.readObject();
            System.out.println("MISMATCH:UNEXPECTED_OK");
        } catch (InvalidClassException e) {
            System.out.println("MISMATCH:ICE:" + (e.classname != null && e.classname.contains("ExplicitVersioned")));
        }
    }
}
