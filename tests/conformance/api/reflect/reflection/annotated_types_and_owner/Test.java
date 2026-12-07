import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;
import java.lang.reflect.AnnotatedArrayType;
import java.lang.reflect.AnnotatedParameterizedType;
import java.lang.reflect.AnnotatedType;
import java.lang.reflect.AnnotatedWildcardType;
import java.lang.reflect.Field;
import java.util.List;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    @Target(ElementType.TYPE_USE)
    public @interface TA {
        String value();
    }

    public static class Outer<T> {
        public class Inner<U> {}
    }

    public @TA("list") List<@TA("wild") ? extends @TA("bound") Number> paramField;
    public @TA("elem") String @TA("outerArr") [] @TA("innerArr") [] arrayField;
    public @TA("owner") Outer<@TA("t") String>.@TA("inner") Inner<@TA("u") Integer> nestedField;

    private static String tag(AnnotatedType at) {
        if (at == null) {
            return "null";
        }
        TA a = at.getAnnotation(TA.class);
        return a == null ? "none" : a.value();
    }

    public static void main(String[] args) throws Exception {
        Field f1 = Test.class.getField("paramField");
        AnnotatedParameterizedType apt = (AnnotatedParameterizedType) f1.getAnnotatedType();
        AnnotatedWildcardType awt = (AnnotatedWildcardType) apt.getAnnotatedActualTypeArguments()[0];
        System.out.println("PARAM:" + tag(apt) + "|WILD:" + tag(awt) + "|UBOUND:" + tag(awt.getAnnotatedUpperBounds()[0]));

        Field f2 = Test.class.getField("arrayField");
        AnnotatedArrayType aat1 = (AnnotatedArrayType) f2.getAnnotatedType();
        AnnotatedArrayType aat2 = (AnnotatedArrayType) aat1.getAnnotatedGenericComponentType();
        System.out.println("ARR:" + tag(aat1) + "|" + tag(aat2) + "|" + tag(aat2.getAnnotatedGenericComponentType()));

        Field f3 = Test.class.getField("nestedField");
        AnnotatedParameterizedType innerType = (AnnotatedParameterizedType) f3.getAnnotatedType();
        AnnotatedType ownerType = innerType.getAnnotatedOwnerType();
        System.out.println("NESTED:" + tag(innerType) + "|OWNER:" + tag(ownerType));
    }
}
