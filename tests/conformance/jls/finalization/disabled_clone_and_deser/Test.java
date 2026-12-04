import finsupport.FinalizationHelper;
import java.io.*;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalized = new AtomicInteger();

    static class Target implements Cloneable, Serializable {
        private static final long serialVersionUID = 1L;
        int v;

        Target(int v) {
            this.v = v;
        }

        Target copy() throws CloneNotSupportedException {
            return (Target) super.clone();
        }

        @Override
        protected void finalize() {
            finalized.incrementAndGet();
        }
    }

    static class CtorThrower {
        CtorThrower() {
            throw new IllegalStateException("fail");
        }

        @Override
        protected void finalize() {
            finalized.incrementAndGet();
        }
    }

    static WeakReference<Target> allocClone() throws CloneNotSupportedException {
        Target t = new Target(1);
        Target c = t.copy();
        return new WeakReference<Target>(c);
    }

    static WeakReference<Object> allocDeser(byte[] bytes) throws Exception {
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(bytes))) {
            return new WeakReference<Object>(ois.readObject());
        }
    }

    static void allocCtorThrow() {
        try {
            new CtorThrower();
        } catch (IllegalStateException expected) {
        }
    }

    static void testCloneDeserCtorThrowSkippedWhenDisabled() throws Exception {
        WeakReference<Target> cloneWeak = allocClone();
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(new Target(2));
        }
        WeakReference<Object> deserWeak = allocDeser(baos.toByteArray());
        allocCtorThrow();

        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> cloneWeak.get() == null && deserWeak.get() == null, 15000),
            "cloned and deserialized objects must still be GC'd when --finalization=disabled"
        );
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.checkEquals(
            finalized.get(),
            0,
            "clone, deserialized, and ctor-throwing objects must not finalize when --finalization=disabled"
        );
    }

    public static void main(String[] args) throws Exception {
        testCloneDeserCtorThrowSkippedWhenDisabled();
        System.out.println("JLS.12.6.DISABLED_CLONE_AND_DESER passed");
    }
}
