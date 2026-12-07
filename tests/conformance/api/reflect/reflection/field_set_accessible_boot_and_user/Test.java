import java.lang.reflect.Field;

public class Test {
    private static final class Holder {
        private int secret = 19;
        private static String tag = "alpha";
    }

    public static void main(String[] args) throws Exception {
        Holder h = new Holder();
        Field f1 = Holder.class.getDeclaredField("secret");
        f1.setAccessible(true);
        f1.setInt(h, 42);
        Field f2 = Holder.class.getDeclaredField("tag");
        f2.setAccessible(true);
        f2.set(null, "beta");

        Field sysOut = System.class.getField("out");
        sysOut.setAccessible(true);

        System.out.println("SECRET:" + f1.getInt(h) + "|TAG:" + f2.get(null) + "|OUT_NONNULL:" + (sysOut.get(null) != null));
    }
}
