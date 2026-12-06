import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.Externalizable;
import java.io.IOException;
import java.io.ObjectInput;
import java.io.ObjectInputStream;
import java.io.ObjectOutput;
import java.io.ObjectOutputStream;
import java.io.Serializable;

public class Test {
    static class NonSerBase {
        int baseInit;
        NonSerBase() {
            this.baseInit = 77;
        }
    }

    static final class CustomSub extends NonSerBase implements Serializable {
        private static final long serialVersionUID = 1L;
        int payload;
        transient String restoredTag;

        CustomSub(int payload) {
            this.payload = payload;
            this.baseInit = 999;
        }

        private void writeObject(ObjectOutputStream out) throws IOException {
            out.defaultWriteObject();
            out.writeUTF("hook-" + payload);
        }

        private void readObject(ObjectInputStream in) throws IOException, ClassNotFoundException {
            in.defaultReadObject();
            this.restoredTag = in.readUTF();
        }
    }

    static final class Replaced implements Serializable {
        private static final long serialVersionUID = 1L;
        final String v;
        Replaced(String v) { this.v = v; }
        private Object writeReplace() { return new ProxyToken(v + ":rep"); }
    }

    static final class ProxyToken implements Serializable {
        private static final long serialVersionUID = 1L;
        final String v;
        ProxyToken(String v) { this.v = v; }
        private Object readResolve() { return new Replaced(v + ":res"); }
    }

    public static final class ExtItem implements Externalizable {
        int x;
        String s;
        public ExtItem() {}
        ExtItem(int x, String s) { this.x = x; this.s = s; }
        @Override
        public void writeExternal(ObjectOutput out) throws IOException {
            out.writeInt(x * 2);
            out.writeUTF(s);
        }
        @Override
        public void readExternal(ObjectInput in) throws IOException {
            this.x = in.readInt();
            this.s = in.readUTF();
        }
    }

    public static void main(String[] args) throws Exception {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(new CustomSub(5));
            oos.writeObject(new Replaced("orig"));
            oos.writeObject(new ExtItem(9, "ext"));
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            CustomSub sub = (CustomSub) ois.readObject();
            Replaced rep = (Replaced) ois.readObject();
            ExtItem ext = (ExtItem) ois.readObject();
            System.out.println("SUB:" + sub.baseInit + "|" + sub.payload + "|" + sub.restoredTag);
            System.out.println("REP:" + rep.v);
            System.out.println("EXT:" + ext.x + "|" + ext.s);
        }
    }
}
