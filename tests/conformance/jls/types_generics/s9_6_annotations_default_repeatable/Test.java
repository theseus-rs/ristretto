import java.lang.annotation.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @interface Tags { Tag[] value(); }
    @Retention(RetentionPolicy.RUNTIME) @Repeatable(Tags.class) @interface Tag { String value(); int rank() default 1; }
    @Tag("a") @Tag(value = "b", rank = 2) static class Target {}
    public static void main(String[] args) {
        Tag[] ts = Target.class.getAnnotationsByType(Tag.class);
        if (ts.length != 2 || !"a".equals(ts[0].value()) || ts[0].rank() != 1 || !"b".equals(ts[1].value()) || ts[1].rank() != 2) {
            throw new AssertionError("repeatable/default mismatch");
        }
        System.out.println("JLS.9.6.ANNOTATIONS_DEFAULT_REPEATABLE passed");
    }
}
