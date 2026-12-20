import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;

@Retention(RetentionPolicy.RUNTIME)
@interface Meta { String value(); }

@Meta("root")
public sealed class Test<T extends Number> permits Test.Sub {
    public record Item<E>(E value, int count) {}

    public static final class Sub extends Test<Integer> {
        @Meta("subMethod")
        public Integer calc(Integer alpha, String beta) {
            return alpha + beta.length();
        }
    }

    public static void main(String[] args) throws Exception {
        Method m = Sub.class.getDeclaredMethod("calc", Integer.class, String.class);
        Parameter[] ps = m.getParameters();
        Class<?> localCls = new Runnable() {
            @Override public void run() {}
        }.getClass();
        System.out.println("classAnn=" + Test.class.getAnnotation(Meta.class).value());
        System.out.println("methAnn=" + m.getAnnotation(Meta.class).value());
        System.out.println("params=" + ps[0].getName() + "," + ps[1].getName());
        System.out.println("nestHost=" + Sub.class.getNestHost().getSimpleName());
        System.out.println("permitted=" + Test.class.getPermittedSubclasses()[0].getSimpleName());
        System.out.println("record=" + Item.class.isRecord() + ":" + Item.class.getRecordComponents()[0].getGenericType());
        System.out.println("enclosing=" + localCls.getEnclosingMethod().getName());
        System.out.println("typeParam=" + Test.class.getTypeParameters()[0].getBounds()[0].getTypeName());
    }
}
