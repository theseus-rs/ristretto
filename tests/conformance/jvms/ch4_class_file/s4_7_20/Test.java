import java.lang.annotation.*;
import java.lang.reflect.*;
public class Test {
    @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.TYPE_USE) @interface TA { String value(); }
    public @TA("ret") String f(@TA("param") int x) { return ""; }
    public static void main(String[] args) throws Exception {
        Method m = Test.class.getMethod("f", int.class);
        TA ret = m.getAnnotatedReturnType().getAnnotation(TA.class);
        TA param = m.getAnnotatedParameterTypes()[0].getAnnotation(TA.class);
        if (ret == null || !"ret".equals(ret.value()) || param == null || !"param".equals(param.value())) {
            throw new AssertionError("RuntimeVisibleTypeAnnotations mismatch");
        }
        System.out.println("JVMS.4.7.20 passed");
    }
}
