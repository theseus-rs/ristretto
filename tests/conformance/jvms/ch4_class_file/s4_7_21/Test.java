import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.CLASS) @Target(ElementType.TYPE_USE) @interface InvisTA {}
    public @InvisTA String f;
    public static void main(String[] args) throws Exception {
        if (Test.class.getField("f").getAnnotatedType().getAnnotations().length != 0) {
            throw new AssertionError("RuntimeInvisibleTypeAnnotations should not be visible");
        }
        System.out.println("JVMS.4.7.21 passed");
    }
}
