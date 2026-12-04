import java.io.*;
import support.Checks;

public class Test {
    enum Op {
        ADD { int apply(int a, int b) { return a + b; } },
        SUB { int apply(int a, int b) { return a - b; } },
        MUL { int apply(int a, int b) { return a * b; } };
        abstract int apply(int a, int b);
    }

    public static void main(String[] args) throws Exception {
        Checks.assertEquals(Op.ADD.apply(6, 7), 13, "ADD");
        Checks.assertEquals(Op.SUB.apply(6, 7), -1, "SUB");
        Checks.assertEquals(Op.MUL.apply(6, 7), 42, "MUL");

        // values() returns a fresh defensive copy each call
        Op[] v1 = Op.values();
        v1[0] = null;
        Op[] v2 = Op.values();
        Checks.assertEquals(v2[0], Op.ADD, "values() defensive copy");

        // valueOf() contracts
        Checks.assertEquals(Op.valueOf("MUL"), Op.MUL, "valueOf");
        Checks.assertThrows(IllegalArgumentException.class, () -> Op.valueOf("NOPE"), "valueOf unknown");
        Checks.assertThrows(NullPointerException.class, () -> Op.valueOf(null), "valueOf null");

        // compareTo matches ordinal order
        Checks.assertTrue(Op.ADD.compareTo(Op.MUL) < 0, "compareTo");
        Checks.assertEquals(Op.SUB.getDeclaringClass(), Op.class, "constant-specific body declaring class");

        // Serialization preserves singleton identity (==)
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(Op.MUL);
        }
        Object read;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            read = ois.readObject();
        }
        Checks.assertTrue(read == Op.MUL, "enum deserialization preserves singleton identity");

        System.out.println("JLS.8.9.ENUM_ADVANCED passed");
    }
}
