import java.lang.reflect.Array;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

public class Test {
    private static final Class<?>[] TYPES = {
        boolean.class, byte.class, short.class, char.class, int.class, long.class, float.class, double.class
    };
    private static final String[] NAMES = {"Boolean", "Byte", "Short", "Char", "Int", "Long", "Float", "Double"};
    private static final Object[] VALUES = {true, (byte) -91, (short) -9012, '\ufedc', 16777217,
                                            9007199254740993L, -3.25f, -0.0d};

    private static boolean widens(int from, int to) {
        if (from == to) return true;
        if (from == 0 || to == 0 || to == 3) return false;
        return from < to;
    }

    private static Object converted(Object value, int to) {
        if (to == 0 || to == 3) return value;
        Number n = value instanceof Character ? Integer.valueOf((Character) value) : (Number) value;
        switch (to) {
            case 1: return n.byteValue();
            case 2: return n.shortValue();
            case 4: return n.intValue();
            case 5: return n.longValue();
            case 6: return n.floatValue();
            case 7: return n.doubleValue();
            default: throw new AssertionError(to);
        }
    }

    private static void checkConversions() throws Exception {
        for (int from = 0; from < TYPES.length; from++) {
            Object source = Array.newInstance(TYPES[from], 3);
            Object value = VALUES[from];
            Array.set(source, 1, value);
            Method setter = Array.class.getMethod("set" + NAMES[from], Object.class, int.class, TYPES[from]);
            for (int to = 0; to < TYPES.length; to++) {
                String pair = TYPES[from] + " to " + TYPES[to];
                boolean valid = widens(from, to);
                Method getter = Array.class.getMethod("get" + NAMES[to], Object.class, int.class);
                try {
                    Object read = getter.invoke(null, source, 1);
                    if (!valid || !converted(value, to).equals(read)) throw new AssertionError("get " + pair);
                } catch (InvocationTargetException ex) {
                    if (valid || !(ex.getCause() instanceof IllegalArgumentException)) throw ex;
                }
                for (boolean boxed : new boolean[] {false, true}) {
                    Object target = Array.newInstance(TYPES[to], 3);
                    Object zero = Array.get(target, 1);
                    try {
                        if (boxed) Array.set(target, 1, value);
                        else setter.invoke(null, target, 1, value);
                        if (!valid) throw new AssertionError("accepted set " + pair);
                    } catch (InvocationTargetException ex) {
                        if (valid || !(ex.getCause() instanceof IllegalArgumentException)) throw ex;
                    } catch (IllegalArgumentException ex) {
                        if (valid || !boxed) throw ex;
                    }
                    Object expected = valid ? converted(value, to) : zero;
                    if (!expected.equals(Array.get(target, 1)) || !zero.equals(Array.get(target, 0))
                            || !zero.equals(Array.get(target, 2))) throw new AssertionError("set " + pair);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        checkConversions();
        Object a = Array.newInstance(int.class, 3);
        Array.setInt(a, 1, 77);
        if (Array.getLength(a) != 3 || Array.getInt(a, 1) != 77 || Array.getLong(a, 1) != 77L) throw new AssertionError("1D");
        int[][] m = (int[][]) Array.newInstance(int.class, 2, 4);
        if (m.length != 2 || m[0].length != 4) throw new AssertionError("multi-D");
        try { Array.getInt(a, 9); throw new AssertionError("expected AIOOBE"); }
        catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("API.REFLECT.ARRAY_API passed");
    }
}
