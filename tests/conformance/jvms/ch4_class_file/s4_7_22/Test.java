import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @interface WithDefault { String value() default "def"; }
    @WithDefault static class UseDefault {}
    public static void main(String[] args) {
        WithDefault w = UseDefault.class.getAnnotation(WithDefault.class);
        if (w == null || !"def".equals(w.value())) throw new AssertionError("AnnotationDefault");
        System.out.println("JVMS.4.7.22 passed");
    }
}
