import java.lang.reflect.*;
public class Test {
    public static void sample(int alpha, String beta) {}
    public static void main(String[] args) throws Exception {
        Parameter[] ps = Test.class.getMethod("sample", int.class, String.class).getParameters();
        if (ps.length != 2 || !ps[0].isNamePresent() || !"alpha".equals(ps[0].getName()) || !"beta".equals(ps[1].getName())) {
            throw new AssertionError("MethodParameters attribute");
        }
        System.out.println("JVMS.4.7.18 passed");
    }
}
