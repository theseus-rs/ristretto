import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    @interface Marker {
        String value();
    }

    static boolean initialized = false;

    @Marker("lazy")
    static class AnnotatedLazy {
        static {
            initialized = true;
            if (true) {
                throw new RuntimeException("static initializer must not run during annotation inspection");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        Class<?> cls = Class.forName(
                Test.class.getName() + "$AnnotatedLazy",
                false,
                Test.class.getClassLoader());
        if (initialized) {
            throw new AssertionError("forName(initialize=false) initialized class");
        }
        if (!cls.isAnnotationPresent(Marker.class)) {
            throw new AssertionError("expected @Marker annotation");
        }
        Marker marker = cls.getAnnotation(Marker.class);
        if (marker == null || !"lazy".equals(marker.value())) {
            throw new AssertionError("unexpected marker: " + marker);
        }
        if (cls.getDeclaredAnnotations().length != 1) {
            throw new AssertionError("expected 1 declared annotation");
        }
        if (initialized) {
            throw new AssertionError("annotation inspection triggered <clinit>");
        }
        System.out.println("API.REFLECT.ANNOTATION_NO_CLINIT passed");
    }
}
