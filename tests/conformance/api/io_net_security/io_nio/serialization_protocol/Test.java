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

        Checks.assertThrows(NotSerializableException.class, () -> toBytes(new NotSer()), "NotSerializableException");

        System.out.println("API.IONIO.SERIALIZATION_PROTOCOL passed");
    }
}
