import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @interface Rt { String value(); }
    @Retention(RetentionPolicy.CLASS) @interface Cls { String value(); }
    @Rt("yes") @Cls("hidden") static class Annotated {}
    public static void main(String[] args) {
        Rt r = Annotated.class.getAnnotation(Rt.class);
        if (r == null || !"yes".equals(r.value())) throw new AssertionError("runtime annotation");
        if (Annotated.class.getAnnotation(Cls.class) != null) throw new AssertionError("class retention visible");
        System.out.println("JVMS.3.15 passed");
    }
}
