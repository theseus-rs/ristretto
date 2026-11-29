import java.lang.reflect.*;
import java.util.List;
public class Test {
    static class Box<T> { List<T> items; }
    public static void main(String[] args) throws Exception {
        TypeVariable<?>[] tv = Box.class.getTypeParameters();
        if (tv.length != 1 || !"T".equals(tv[0].getName())) throw new AssertionError("class Signature");
        Type ft = Box.class.getDeclaredField("items").getGenericType();
        if (!(ft instanceof ParameterizedType)) throw new AssertionError("field Signature");
        System.out.println("JVMS.4.7.9 passed");
    }
}
