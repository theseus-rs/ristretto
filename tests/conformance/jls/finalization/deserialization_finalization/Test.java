import finsupport.FinalizationHelper;
import java.io.*;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger serFinalized = new AtomicInteger();
    static final AtomicInteger extFinalized = new AtomicInteger();

    static class SerTarget implements Serializable {
        private static final long serialVersionUID = 1L;
        int tag;

        SerTarget(int tag) {
            this.tag = tag;
        }

        @Override
        protected void finalize() throws Throwable {
            if (tag == 777) {
                serFinalized.incrementAndGet();
            }
            super.finalize();
        }
    }

    public static class ExtTarget implements Externalizable {
        int tag;

        public ExtTarget() {}

        public ExtTarget(int tag) {
            this.tag = tag;
        }

        @Override
        public void writeExternal(ObjectOutput out) throws IOException {
            out.writeInt(tag);
        }

        @Override
        public void readExternal(ObjectInput in) throws IOException {
            tag = in.readInt();
        }

        @Override
        protected void finalize() throws Throwable {
            if (tag == 888) {
                extFinalized.incrementAndGet();
            }
            super.finalize();
        }
    }

    static byte[] serialize(Object obj) throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(obj);
        }
        return baos.toByteArray();
    }

    static void deserializeAndDrop(byte[] bytes) throws Exception {
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(bytes))) {
            Object obj = ois.readObject();
            FinalizationHelper.check(obj != null, "deserialized null");
        }
    }

    static void testSerializableFinalized() throws Exception {
        SerTarget original = new SerTarget(1); // different tag so only deserialized copy increments
        byte[] bytes = serialize(new SerTarget(777));
        // Keep a separate helper method to avoid retaining deserialized ref; first wait for original(777) if any:
        serFinalized.set(0);
        // Wait until the temporary SerTarget(777) passed to serialize() is finalized first:
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> serFinalized.get() >= 1, 15000),
            "serialized source object not finalized"
        );
        int beforeDeser = serFinalized.get();
        deserializeAndDrop(bytes);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> serFinalized.get() == beforeDeser + 1, 15000),
            "deserialized Serializable object was not finalized"
        );
        FinalizationHelper.checkEquals(original.tag, 1, "keep original alive");
    }

    static void testExternalizableFinalized() throws Exception {
        byte[] bytes = serialize(new ExtTarget(888));
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> extFinalized.get() >= 1, 15000),
            "source Externalizable object not finalized"
        );
        int beforeDeser = extFinalized.get();
        deserializeAndDrop(bytes);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> extFinalized.get() == beforeDeser + 1, 15000),
            "deserialized Externalizable object was not finalized"
        );
    }

    public static void main(String[] args) throws Exception {
        testSerializableFinalized();
        testExternalizableFinalized();
        System.out.println("JLS.12.6.DESERIALIZATION_FINALIZATION passed");
    }
}
