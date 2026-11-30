import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.CLASS) @interface Invis {}
    @Retention(RetentionPolicy.RUNTIME) @interface Vis {}
    public static void m(@Invis @Vis int x) {}
    public static void main(String[] args) throws Exception {
        Annotation[][] anns = Test.class.getMethod("m", int.class).getParameterAnnotations();
        if (anns.length != 1 || anns[0].length != 1 || anns[0][0].annotationType() != Vis.class) {
            throw new AssertionError("RuntimeInvisibleParameterAnnotations should be absent");
        }
        System.out.println("JVMS.4.7.19 passed");
    }
}
