import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Inherited @interface Inh {}
    @Retention(RetentionPolicy.RUNTIME) @interface NotInh {}
    @Inh @NotInh static class Base {}
    static class Sub extends Base {}
    public static void main(String[] args) {
        if (!Sub.class.isAnnotationPresent(Inh.class) || Sub.class.isAnnotationPresent(NotInh.class)) {
            throw new AssertionError("inheritance");
        }
        if (Sub.class.getDeclaredAnnotations().length != 0) throw new AssertionError("declared");
        System.out.println("API.REFLECT.ANNOTATIONS_INHERITANCE passed");
    }
}
