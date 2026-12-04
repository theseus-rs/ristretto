import java.io.*;
import java.util.concurrent.atomic.AtomicInteger;
import support.Checks;

public class Test {
    static final AtomicInteger canonicalCalls = new AtomicInteger();

    record Pair<A, B>(A first, B second) {}

    record SerialRec(int x, double d) implements Serializable {
        SerialRec {
            canonicalCalls.incrementAndGet();
            if (x < 0) throw new IllegalArgumentException("negative x");
        }
    }

    public static void main(String[] args) throws Exception {
        // Local record
        record Local(String k, int v) {}
        Local l1 = new Local("a", 1);
        Local l2 = new Local("a", 1);
        Checks.assertEquals(l1, l2, "local record equals");
        Checks.assertEquals(l1.hashCode(), l2.hashCode(), "local record hashCode");
        Checks.assertTrue(Local.class.isRecord(), "local record isRecord");

        // Generic record
        Pair<String, Integer> p = new Pair<>("k", 42);
        Checks.assertEquals(p.first(), "k", "generic first");
        Checks.assertEquals(p.second(), Integer.valueOf(42), "generic second");

        // Record equals/hashCode uses Double.compare semantics (NaN == NaN, -0.0 != +0.0)
        SerialRec nan1 = new SerialRec(1, Double.NaN);
        SerialRec nan2 = new SerialRec(1, Double.NaN);
        Checks.assertEquals(nan1, nan2, "record NaN equals NaN");
        Checks.assertEquals(nan1.hashCode(), nan2.hashCode(), "record NaN hashCode");

        SerialRec pz = new SerialRec(1, 0.0);
        SerialRec nz = new SerialRec(1, -0.0);
        Checks.assertFalse(pz.equals(nz), "record +0.0 != -0.0");

        // Record serialization invokes canonical constructor on deserialize!
        int before = canonicalCalls.get();
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(new SerialRec(7, 3.5));
        }
        Checks.assertEquals(canonicalCalls.get(), before + 1, "created once");
        SerialRec deser;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            deser = (SerialRec) ois.readObject();
        }
        Checks.assertEquals(canonicalCalls.get(), before + 2, "deserialization invoked canonical constructor");
        Checks.assertEquals(deser, new SerialRec(7, 3.5), "deserialized record equals");

        System.out.println("JLS.8.10.RECORDS_DEEP passed");
    }
}
