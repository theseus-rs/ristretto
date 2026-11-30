import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface TA { int value(); }
    public Map<@TA(0) String, @TA(1) Integer> mapField;
    public static void main(String[] args) throws Exception {
        AnnotatedParameterizedType apt = (AnnotatedParameterizedType) Test.class.getField("mapField").getAnnotatedType();
        AnnotatedType[] argsT = apt.getAnnotatedActualTypeArguments();
        if (argsT[0].getAnnotation(TA.class).value() != 0 || argsT[1].getAnnotation(TA.class).value() != 1) {
            throw new AssertionError("type argument indices");
        }
        System.out.println("JVMS.4.7.20.2.TYPE_ARGUMENT passed");
    }
}
