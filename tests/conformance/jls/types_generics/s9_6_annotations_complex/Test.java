import java.lang.annotation.*;
import support.Checks;

public class Test {
    enum Mode { FAST, SAFE }

    @Retention(RetentionPolicy.RUNTIME)
    @interface Nested { String tag(); }

    @Inherited
    @Retention(RetentionPolicy.RUNTIME)
    @Target(ElementType.TYPE)
    @interface Rich {
        int num() default 7;
        String text();
        Mode mode() default Mode.SAFE;
        Class<?> type() default Object.class;
        Nested nested() default @Nested(tag = "def");
        int[] arr() default {1, 2, 3};
    }

    @Retention(RetentionPolicy.RUNTIME)
    @interface Tags { Tag[] value(); }

    @Retention(RetentionPolicy.RUNTIME)
    @Repeatable(Tags.class)
    @interface Tag { String value(); }

    @Rich(text = "base", mode = Mode.FAST, type = String.class, nested = @Nested(tag = "custom"), arr = {4, 5})
    @Tag("one")
    @Tag("two")
    static class Base {}

    static class Sub extends Base {}

    @Rich(text = "base", mode = Mode.FAST, type = String.class, nested = @Nested(tag = "custom"), arr = {4, 5})
    static class Identical {}

    public static void main(String[] args) {
        Rich rBase = Base.class.getAnnotation(Rich.class);
        Rich rSub = Sub.class.getAnnotation(Rich.class);
        Rich rId = Identical.class.getAnnotation(Rich.class);

        Checks.assertTrue(rBase != null && rSub != null, "@Inherited visible on Sub");
        Checks.assertTrue(Sub.class.getDeclaredAnnotation(Rich.class) == null, "not declared on Sub");
        Checks.assertEquals(rBase, rSub, "inherited annotation equals");
        Checks.assertEquals(rBase, rId, "structurally equal annotations equals()");
        Checks.assertEquals(rBase.hashCode(), rId.hashCode(), "annotation hashCode()");
        Checks.assertEquals(rBase.num(), 7, "default int");
        Checks.assertEquals(rBase.mode(), Mode.FAST, "enum element");
        Checks.assertEquals(rBase.type(), String.class, "Class element");
        Checks.assertEquals(rBase.nested().tag(), "custom", "nested annotation element");
        Checks.assertEquals(rBase.arr().length, 2, "array element len");
        Checks.assertEquals(rBase.annotationType(), Rich.class, "annotationType");

        Tag[] tags = Base.class.getAnnotationsByType(Tag.class);
        Checks.assertEquals(tags.length, 2, "repeatable count");
        Checks.assertEquals(tags[0].value(), "one", "tag 0");
        Checks.assertEquals(tags[1].value(), "two", "tag 1");
        Checks.assertTrue(Base.class.getAnnotation(Tags.class) != null, "synthesized container present");

        System.out.println("JLS.9.6.ANNOTATIONS_COMPLEX passed");
    }
}
