import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @interface Visible { int n(); }
    @Visible(n = 42) static class Marked {}
    public static void main(String[] args) {
        Visible v = Marked.class.getAnnotation(Visible.class);
        if (v == null || v.n() != 42) throw new AssertionError("RuntimeVisibleAnnotations");
        System.out.println("JVMS.4.7.16 passed");
    }
}
