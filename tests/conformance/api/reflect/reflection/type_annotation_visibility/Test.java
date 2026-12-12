import java.lang.annotation.Annotation;
import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;
import java.lang.reflect.AnnotatedType;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    @Target(ElementType.TYPE_USE)
    public @interface VisibleTypeAnn {}

    @Retention(RetentionPolicy.CLASS)
    @Target(ElementType.TYPE_USE)
    public @interface InvisibleTypeAnn {}

    public static class Base {}

    public static class Sample extends @VisibleTypeAnn @InvisibleTypeAnn Base {
        public @VisibleTypeAnn @InvisibleTypeAnn String bothField;
        public @InvisibleTypeAnn String invisibleOnlyField;

        public Sample(@VisibleTypeAnn @InvisibleTypeAnn String ctorArg, @InvisibleTypeAnn int invArg) {}

        public @VisibleTypeAnn @InvisibleTypeAnn String bothMethod(
                @VisibleTypeAnn @InvisibleTypeAnn int param,
                @InvisibleTypeAnn String invParam) {
            return invParam + param;
        }

        public @InvisibleTypeAnn String invisibleOnlyMethod() {
            return "ok";
        }
    }

    private static String describe(AnnotatedType type) {
        List<String> names = new ArrayList<>();
        for (Annotation a : type.getAnnotations()) {
            names.add(a.annotationType().getSimpleName());
        }
        Collections.sort(names);
        return names.toString();
    }

    public static void main(String[] args) throws Exception {
        Field fBoth = Sample.class.getDeclaredField("bothField");
        Field fInv = Sample.class.getDeclaredField("invisibleOnlyField");
        Method mBoth = Sample.class.getDeclaredMethod("bothMethod", int.class, String.class);
        Method mInv = Sample.class.getDeclaredMethod("invisibleOnlyMethod");
        Constructor<Sample> ctor = Sample.class.getDeclaredConstructor(String.class, int.class);

        System.out.println("CLASS_SUPER:" + describe(Sample.class.getAnnotatedSuperclass()));
        System.out.println("FIELD_BOTH:" + describe(fBoth.getAnnotatedType()));
        System.out.println("FIELD_INV:" + describe(fInv.getAnnotatedType()));
        System.out.println("METHOD_RET_BOTH:" + describe(mBoth.getAnnotatedReturnType()));
        System.out.println("METHOD_PARAM0_BOTH:" + describe(mBoth.getAnnotatedParameterTypes()[0]));
        System.out.println("METHOD_PARAM1_INV:" + describe(mBoth.getAnnotatedParameterTypes()[1]));
        System.out.println("METHOD_RET_INV:" + describe(mInv.getAnnotatedReturnType()));
        System.out.println("CTOR_PARAM0_BOTH:" + describe(ctor.getAnnotatedParameterTypes()[0]));
        System.out.println("CTOR_PARAM1_INV:" + describe(ctor.getAnnotatedParameterTypes()[1]));
    }
}
