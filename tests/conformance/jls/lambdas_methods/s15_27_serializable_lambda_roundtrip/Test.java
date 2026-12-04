import java.io.*;
import java.util.function.IntUnaryOperator;
import support.Checks;

public class Test {
    interface SerOp extends IntUnaryOperator, Serializable {}

    static SerOp makeAdder(final int offset, final int scale) {
        return x -> x * scale + offset;
    }

    public static void main(String[] args) throws Exception {
        SerOp op = makeAdder(7, 3);
        Checks.assertEquals(op.applyAsInt(10), 37, "before serialization");

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(op);
        }
        SerOp restored;
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            restored = (SerOp) ois.readObject();
        }
        Checks.assertEquals(restored.applyAsInt(10), 37, "after serialization");
        Checks.assertEquals(restored.applyAsInt(0), 7, "captured offset preserved");

        System.out.println("JLS.15.27.SERIALIZABLE_LAMBDA_ROUNDTRIP passed");
    }
}
