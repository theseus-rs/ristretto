import java.lang.annotation.Annotation;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.reflect.Constructor;
import java.util.Arrays;

public class Test {
    @Retention(RetentionPolicy.RUNTIME)
    @interface Tag {
        String value();
    }

    class Inner {
        Inner(@Tag("p1") int a, @Tag("p2") String b) {}
    }

    enum Color {
        RED(1);
        Color(@Tag("code") int code) {}
    }

    private static String describe(Annotation[][] annos) {
        StringBuilder sb = new StringBuilder("[");
        for (int i = 0; i < annos.length; i++) {
            if (i > 0) sb.append(",");
            sb.append(annos[i].length);
            for (Annotation a : annos[i]) {
                if (a instanceof Tag) {
                    sb.append(":").append(((Tag) a).value());
                }
            }
        }
        sb.append("]");
        return sb.toString();
    }

    public static void main(String[] args) throws Exception {
        Constructor<?> innerCtor = Inner.class.getDeclaredConstructors()[0];
        Constructor<?> enumCtor = Color.class.getDeclaredConstructors()[0];
        System.out.println("INNER_CNT:" + innerCtor.getParameterCount() + "|ANNOS:" + describe(innerCtor.getParameterAnnotations()));
        System.out.println("ENUM_CNT:" + enumCtor.getParameterCount() + "|ANNOS:" + describe(enumCtor.getParameterAnnotations()));
    }
}
