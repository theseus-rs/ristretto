import java.lang.reflect.Field;
public class Test {
    private int iv = 10;
    public static long sv = 20L;
    public static void main(String[] args) throws Exception {
        Test t = new Test();
        Field f = Test.class.getDeclaredField("iv");
        f.setAccessible(true);
        if (f.getInt(t) != 10 || f.getLong(t) != 10L) throw new AssertionError("widening get");
        f.setInt(t, 33);
        if (t.iv != 33) throw new AssertionError("setInt");
        Field sf = Test.class.getField("sv");
        sf.setLong(null, 99L);
        if (sv != 99L) throw new AssertionError("static setLong");
        try { f.set(t, "wrong"); throw new AssertionError("expected IAE"); } catch (IllegalArgumentException expected) {}
        System.out.println("API.REFLECT.FIELD_ACCESS passed");
    }
}
