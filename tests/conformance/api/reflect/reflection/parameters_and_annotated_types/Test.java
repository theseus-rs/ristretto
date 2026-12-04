import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.List;
import support.Checks;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    @Target(ElementType.TYPE_USE)
    @interface TypeTag { String value(); }

    public @TypeTag("ret") List<@TypeTag("arg") String> sample(final int alpha, String... beta) {
        return null;
    }

    public static void main(String[] args) throws Exception {
        Method m = Test.class.getMethod("sample", int.class, String[].class);
        Parameter[] params = m.getParameters();
        Checks.assertEquals(params.length, 2, "param count");
        Checks.assertTrue(params[0].isNamePresent(), "-parameters enabled");
        Checks.assertEquals(params[0].getName(), "alpha", "param 0 name");
        Checks.assertTrue(Modifier.isFinal(params[0].getModifiers()), "param 0 final");
        Checks.assertEquals(params[1].getName(), "beta", "param 1 name");
        Checks.assertTrue(params[1].isVarArgs(), "param 1 varargs");

        AnnotatedType retType = m.getAnnotatedReturnType();
        TypeTag retTag = retType.getAnnotation(TypeTag.class);
        Checks.assertTrue(retTag != null && "ret".equals(retTag.value()), "return TYPE_USE annotation");
        Checks.assertTrue(retType instanceof AnnotatedParameterizedType, "AnnotatedParameterizedType");
        AnnotatedType[] argTypes = ((AnnotatedParameterizedType) retType).getAnnotatedActualTypeArguments();
        Checks.assertEquals(argTypes.length, 1, "1 type arg");
        TypeTag argTag = argTypes[0].getAnnotation(TypeTag.class);
        Checks.assertTrue(argTag != null && "arg".equals(argTag.value()), "type argument TYPE_USE annotation");

        System.out.println("API.REFLECT.PARAMETERS_AND_ANNOTATED_TYPES passed");
    }
}
