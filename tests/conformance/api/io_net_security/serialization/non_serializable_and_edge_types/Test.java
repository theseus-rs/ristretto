import java.io.*;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.util.*;

public class Test {
    enum Color { RED, GREEN, BLUE }

    static class PlainNonSer {
        int x = 5;
    }

    static class Box implements Serializable {
        private static final long serialVersionUID = 1L;
        final String name;
        Box(String name) { this.name = name; }
    }

    public static void main(String[] args) throws Exception {
        // 1. NotSerializableException aborts stream -> WriteAbortedException on read
        ByteArrayOutputStream badOut = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(badOut)) {
            oos.writeObject("before-error");
            try {
                oos.writeObject(new PlainNonSer());
                System.out.println("NONSER_WRITE:OK");
            } catch (NotSerializableException e) {
                System.out.println("NONSER_WRITE:NSE");
            }
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(badOut.toByteArray()))) {
            System.out.println("NONSER_READ1:" + ois.readObject());
            try {
                ois.readObject();
                System.out.println("NONSER_READ2:OK");
            } catch (WriteAbortedException e) {
                System.out.println("NONSER_READ2:WAE:" + (e.detail instanceof NotSerializableException));
            }
        }

        // 2. writeUnshared / readUnshared identity and InvalidObjectException on back-reference
        Box b = new Box("shared-box");
        ByteArrayOutputStream unshOut = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(unshOut)) {
            oos.writeUnshared(b);
            oos.writeUnshared(b);
            oos.writeObject(b);
            oos.writeObject(b);
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(unshOut.toByteArray()))) {
            Box u1 = (Box) ois.readUnshared();
            Box u2 = (Box) ois.readUnshared();
            Box s1 = (Box) ois.readObject();
            try {
                ois.readUnshared();
                System.out.println("UNSHARED_BACKREF:OK");
            } catch (InvalidObjectException e) {
                System.out.println("UNSHARED_BACKREF:IOE");
            }
            System.out.println("UNSHARED_DIFF:" + (u1 != u2) + "|VALS=" + u1.name + "," + s1.name);
        }

        // 3. Rich JDK types + nested arrays
        int[][][] cube = { { { 1, 2 }, { 3 } }, { { 4, 5, 6 } } };
        BigInteger bi = new BigInteger("123456789012345678901234567890");
        BigDecimal bd = new BigDecimal("98765.432100");
        BitSet bs = new BitSet();
        bs.set(1); bs.set(63); bs.set(130);
        UUID uuid = UUID.fromString("123e4567-e89b-12d3-a456-426614174000");
        EnumSet<Color> es = EnumSet.of(Color.RED, Color.BLUE);
        EnumMap<Color, Integer> em = new EnumMap<Color, Integer>(Color.class);
        em.put(Color.GREEN, 7);
        em.put(Color.BLUE, 9);

        ByteArrayOutputStream richOut = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(richOut)) {
            oos.writeObject(cube);
            oos.writeObject(bi);
            oos.writeObject(bd);
            oos.writeObject(bs);
            oos.writeObject(uuid);
            oos.writeObject(es);
            oos.writeObject(em);
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(richOut.toByteArray()))) {
            int[][][] rCube = (int[][][]) ois.readObject();
            BigInteger rBi = (BigInteger) ois.readObject();
            BigDecimal rBd = (BigDecimal) ois.readObject();
            BitSet rBs = (BitSet) ois.readObject();
            UUID rUuid = (UUID) ois.readObject();
            Object rEs = ois.readObject();
            Object rEm = ois.readObject();
            System.out.println("CUBE:" + Arrays.deepToString(rCube));
            System.out.println("NUMS:" + rBi.equals(bi) + "," + (rBd.compareTo(bd) == 0 && rBd.scale() == bd.scale()));
            System.out.println("MISC:" + rBs.equals(bs) + "," + rUuid.equals(uuid) + "," + rEs.equals(es) + "," + rEm.equals(em));
        }
    }
}
