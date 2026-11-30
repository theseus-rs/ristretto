import java.util.*;
public class Test {
    public static <T extends Number> T id(T v) { return v; }
    public static void main(String[] args) throws Exception {
        // Erased descriptor is (Ljava/lang/Number;)Ljava/lang/Number;
        if (Test.class.getMethod("id", Number.class).invoke(null, Integer.valueOf(7)).equals(Integer.valueOf(7)) == false) {
            throw new AssertionError("erased lookup");
        }
        if (Test.class.getMethod("id", Number.class).getTypeParameters().length != 1) {
            throw new AssertionError("generic signature missing");
        }
        System.out.println("JVMS.4.7.9.ERASURE passed");
    }
}
