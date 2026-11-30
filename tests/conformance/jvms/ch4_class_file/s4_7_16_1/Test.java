import java.lang.annotation.*;
public class Test {
    enum Kind { A, B }
    @Retention(RetentionPolicy.RUNTIME)
    @interface Rich { int i(); String s(); Class<?> c(); Kind k(); int[] arr(); }
    @Rich(i = 7, s = "hi", c = String.class, k = Kind.B, arr = {1, 2})
    static class Host {}
    public static void main(String[] args) {
        Rich r = Host.class.getAnnotation(Rich.class);
        if (r == null || r.i() != 7 || !"hi".equals(r.s()) || r.c() != String.class
                || r.k() != Kind.B || r.arr().length != 2 || r.arr()[1] != 2) {
            throw new AssertionError("element_value decoding");
        }
        System.out.println("JVMS.4.7.16.1 passed");
    }
}
