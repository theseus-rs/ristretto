import java.io.*;
import support.Checks;

public class Test {
    static class CustomSer implements Serializable {
        private static final long serialVersionUID = 1L;
        transient int computed;
        String base;

        CustomSer(String base) {
            this.base = base;
            this.computed = base.length() * 10;
        }

        private void writeObject(ObjectOutputStream out) throws IOException {
            out.defaultWriteObject();
            out.writeInt(computed + 1);
        }

        private void readObject(ObjectInputStream in) throws IOException, ClassNotFoundException {
            in.defaultReadObject();
            this.computed = in.readInt() - 1;
        }
    }

    static class ProxyOrigin implements Serializable {
        private static final long serialVersionUID = 1L;
        final int v;
        ProxyOrigin(int v) { this.v = v; }
        private Object writeReplace() { return new SerProxy(v * 2); }
    }

    static class SerProxy implements Serializable {
        private static final long serialVersionUID = 1L;
        final int doubled;
        SerProxy(int doubled) { this.doubled = doubled; }
        private Object readResolve() { return new ProxyOrigin(doubled / 2); }
    }

    public static class ExtBean implements Externalizable {
        int n;
        String s;
        public ExtBean() {}
        public ExtBean(int n, String s) { this.n = n; this.s = s; }
        @Override public void writeExternal(ObjectOutput out) throws IOException { out.writeInt(n); out.writeUTF(s); }
        @Override public void readExternal(ObjectInput in) throws IOException { n = in.readInt(); s = in.readUTF(); }
    }

    static class Parent {
        static int calls;
        int initialized;
        Parent() { initialized = ++calls; }
    }

    static class Child extends Parent implements Serializable {
        private static final long serialVersionUID = 1L;
        static int calls;
        Child self;
        Child() { calls++; self = this; }
    }

    static class NeedsArgument {
        NeedsArgument(int value) {}
    }

    static class InvalidChild extends NeedsArgument implements Serializable {
        private static final long serialVersionUID = 1L;
        InvalidChild() { super(1); }
    }

    static class NotSer { int x = 1; }

    static byte[] toBytes(Object obj) throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(obj);
        }
        return baos.toByteArray();
    }

    static Object fromBytes(byte[] bytes) throws Exception {
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(bytes))) {
            return ois.readObject();
        }
    }

    public static void main(String[] args) throws Exception {
        CustomSer cs = (CustomSer) fromBytes(toBytes(new CustomSer("hello")));
        Checks.assertEquals(cs.base, "hello", "custom base");
        Checks.assertEquals(cs.computed, 50, "custom writeObject/readObject restored transient");

        ProxyOrigin po = (ProxyOrigin) fromBytes(toBytes(new ProxyOrigin(21)));
        Checks.assertEquals(po.v, 21, "writeReplace/readResolve proxy round-trip");

        ExtBean eb = (ExtBean) fromBytes(toBytes(new ExtBean(99, "ext")));
        Checks.assertEquals(eb.n, 99, "Externalizable int");
        Checks.assertEquals(eb.s, "ext", "Externalizable UTF");

        Child source = new Child();
        source.initialized = 99;
        Object[] graph = (Object[]) fromBytes(toBytes(new Object[]{source, source}));
        Child copy = (Child) graph[0];
        Checks.assertTrue(copy != source && copy == graph[1] && copy == copy.self, "shared and cyclic references");
        Checks.assertEquals(Child.calls, 1, "deserialization skips serializable constructors");
        Checks.assertEquals(Parent.calls, 2, "deserialization calls the first nonserializable constructor");
        Checks.assertEquals(copy.initialized, 2, "nonserializable state comes from the constructor");
        byte[] invalid = toBytes(new InvalidChild());
        Checks.assertThrows(InvalidClassException.class, () -> fromBytes(invalid), "parent has no default constructor");

        Checks.assertThrows(NotSerializableException.class, () -> toBytes(new NotSer()), "NotSerializableException");

        System.out.println("API.IONIO.SERIALIZATION_PROTOCOL passed");
    }
}
