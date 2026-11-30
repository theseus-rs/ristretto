import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface TA { String value(); }
    public static class Outer { public class Inner {} }
    public @TA("elem") String @TA("arr") [] arrField;
    public Outer.@TA("inner") Inner innerField;
    public List<@TA("wc") ? extends @TA("bound") Number> wcField;
    public static void main(String[] args) throws Exception {
        AnnotatedArrayType aat = (AnnotatedArrayType) Test.class.getField("arrField").getAnnotatedType();
        if (!"arr".equals(aat.getAnnotation(TA.class).value())
                || !"elem".equals(aat.getAnnotatedGenericComponentType().getAnnotation(TA.class).value())) {
            throw new AssertionError("array type_path");
        }
        AnnotatedType in = Test.class.getField("innerField").getAnnotatedType();
        if (!"inner".equals(in.getAnnotation(TA.class).value())) throw new AssertionError("nested type_path");
        AnnotatedParameterizedType apt = (AnnotatedParameterizedType) Test.class.getField("wcField").getAnnotatedType();
        AnnotatedWildcardType awt = (AnnotatedWildcardType) apt.getAnnotatedActualTypeArguments()[0];
        if (!"wc".equals(awt.getAnnotation(TA.class).value())
                || !"bound".equals(awt.getAnnotatedUpperBounds()[0].getAnnotation(TA.class).value())) {
            throw new AssertionError("wildcard type_path");
        }
        System.out.println("JVMS.4.7.20.2 passed");
    }
}
