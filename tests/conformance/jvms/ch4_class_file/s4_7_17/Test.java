import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.CLASS) @interface Invisible { String value(); }
    @Invisible("secret") static class Marked {}
    public static void main(String[] args) {
        if (Marked.class.getAnnotations().length != 0) {
            throw new AssertionError("RuntimeInvisibleAnnotations exposed at runtime");
        }
        System.out.println("JVMS.4.7.17 passed");
    }
}
