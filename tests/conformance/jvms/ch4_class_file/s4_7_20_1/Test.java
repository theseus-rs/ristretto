import java.lang.annotation.*;
import java.lang.reflect.*;
import java.io.IOException;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface TA { int value(); }
    public static class Box<@TA(1) T extends @TA(2) Number> {
        public @TA(3) String field;
        public void m() throws @TA(4) IOException {}
    }
    public static void main(String[] args) throws Exception {
        TypeVariable<?> tv = Box.class.getTypeParameters()[0];
        if (tv.getAnnotation(TA.class).value() != 1) throw new AssertionError("target 0x00");
        if (tv.getAnnotatedBounds()[0].getAnnotation(TA.class).value() != 2) throw new AssertionError("target 0x11");
        if (Box.class.getField("field").getAnnotatedType().getAnnotation(TA.class).value() != 3) throw new AssertionError("target 0x13");
        if (Box.class.getMethod("m").getAnnotatedExceptionTypes()[0].getAnnotation(TA.class).value() != 4) throw new AssertionError("target 0x17");
        System.out.println("JVMS.4.7.20.1 passed");
    }
}
