import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;

public class Annotated {
    @Retention(RetentionPolicy.RUNTIME)
    public @interface Tag {
        String value() default "default-tag";
    }

    @Tag("custom")
    public static String greet(String target) {
        return "hi " + target;
    }
}
