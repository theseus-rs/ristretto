import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InvalidObjectException;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.io.Serializable;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;

public class Test {
    public interface Greeter {
        String greet(String who);
    }

    static final class SerHandler implements InvocationHandler, Serializable {
        private static final long serialVersionUID = 1L;
        final String prefix;
        SerHandler(String prefix) { this.prefix = prefix; }
        @Override
        public Object invoke(Object proxy, Method method, Object[] args) {
            return prefix + ":" + args[0];
        }
    }

    public record PositiveRange(int low, int high) implements Serializable {
        public PositiveRange {
            if (low < 0 || high < low) {
                throw new IllegalArgumentException("invalid range");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        Greeter g = (Greeter) Proxy.newProxyInstance(
                Greeter.class.getClassLoader(),
                new Class<?>[] { Greeter.class },
                new SerHandler("hi"));
        PositiveRange r = new PositiveRange(3, 9);

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(g);
            oos.writeObject(r);
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            Greeter rg = (Greeter) ois.readObject();
            PositiveRange rr = (PositiveRange) ois.readObject();
            System.out.println("PROXY:" + rg.greet("world"));
            System.out.println("RECORD:" + rr.low() + ".." + rr.high() + "|EQ:" + r.equals(rr));
        }

        // Verify deserialization rejects invalid serialized record bytes (low=10, high=5 -> InvalidObjectException).
        byte[] validBytes;
        ByteArrayOutputStream rb = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(rb)) {
            oos.writeObject(new PositiveRange(5, 10));
        }
        validBytes = rb.toByteArray();
        // Locate 0x0000000A (high=10) followed by 0x00000005 (low=5) in alphabetical field order (high, low) and swap.
        for (int i = 0; i + 7 < validBytes.length; i++) {
            if (validBytes[i] == 0 && validBytes[i + 1] == 0 && validBytes[i + 2] == 0 && validBytes[i + 3] == 10
                    && validBytes[i + 4] == 0 && validBytes[i + 5] == 0 && validBytes[i + 6] == 0 && validBytes[i + 7] == 5) {
                validBytes[i + 3] = 5;
                validBytes[i + 7] = 10;
                break;
            }
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(validBytes))) {
            ois.readObject();
            System.out.println("BAD_RECORD:UNEXPECTED_OK");
        } catch (InvalidObjectException e) {
            System.out.println("BAD_RECORD:InvalidObjectException");
        }
    }
}
