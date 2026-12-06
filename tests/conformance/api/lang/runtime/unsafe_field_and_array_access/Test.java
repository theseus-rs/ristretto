import java.lang.reflect.Array;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.Objects;
import sun.misc.Unsafe;

public class Test {
    static class Fields {
        boolean flag;
        byte tiny;
        short small;
        char letter;
        int number;
        long wide;
        float single;
        double fraction;
        Object reference;
    }

    static void checkLocation(Unsafe unsafe, Object base, long offset, String suffix,
                              Class<?> type, Object first, Object second) throws Exception {
        Class<?> api = Unsafe.class;
        Method read = api.getMethod("get" + suffix, Object.class, long.class);
        Method readVolatile = api.getMethod("get" + suffix + "Volatile", Object.class, long.class);
        Method write = api.getMethod("put" + suffix, Object.class, long.class, type);
        Method writeVolatile = api.getMethod("put" + suffix + "Volatile", Object.class, long.class, type);
        write.invoke(unsafe, base, offset, first);
        if (!Objects.equals(readVolatile.invoke(unsafe, base, offset), first)) {
            throw new AssertionError("volatile read of " + suffix);
        }
        writeVolatile.invoke(unsafe, base, offset, second);
        if (!Objects.equals(read.invoke(unsafe, base, offset), second)) {
            throw new AssertionError("plain read of " + suffix);
        }
    }

    public static void main(String[] args) throws Exception {
        Field instance = Unsafe.class.getDeclaredField("theUnsafe");
        instance.setAccessible(true);
        Unsafe unsafe = (Unsafe) instance.get(null);
        Fields fields = new Fields();
        Object[][] rows = {
            {"flag", "Boolean", true, false}, {"tiny", "Byte", (byte) 126, (byte) -127},
            {"small", "Short", (short) 1300, (short) -261}, {"letter", "Char", 'x', '\u20ac'},
            {"number", "Int", 0x123456, -17}, {"wide", "Long", 1L << 50, -(1L << 48)},
            {"single", "Float", 3.25f, -0.0f}, {"fraction", "Double", -7.75, -0.0},
            {"reference", "Object", new Object(), new Object()}
        };
        for (Object[] row : rows) {
            Field field = Fields.class.getDeclaredField((String) row[0]);
            Class<?> type = field.getType();
            String suffix = (String) row[1];
            checkLocation(unsafe, fields, unsafe.objectFieldOffset(field), suffix, type, row[2], row[3]);
            if (!Objects.equals(field.get(fields), row[3])) throw new AssertionError(field.getName());

            Object array = Array.newInstance(type, 3);
            Array.set(array, 0, row[2]);
            long second = (long) unsafe.arrayBaseOffset(array.getClass()) + unsafe.arrayIndexScale(array.getClass());
            checkLocation(unsafe, array, second, suffix, type, row[2], row[3]);
            if (!Objects.equals(Array.get(array, 0), row[2]) || !Objects.equals(Array.get(array, 1), row[3])) {
                throw new AssertionError("array slot or adjacent element of " + suffix);
            }
        }
        System.out.println("field and array access passed");
    }
}
