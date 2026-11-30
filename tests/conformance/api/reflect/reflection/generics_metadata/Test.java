import java.lang.reflect.*;
import java.util.*;
public class Test<T extends Comparable<T>> {
    public List<? super Integer> f;
    public T[] arr;
    public static void main(String[] args) throws Exception {
        TypeVariable<?> tv = Test.class.getTypeParameters()[0];
        if (!"T".equals(tv.getName()) || !(tv.getBounds()[0] instanceof ParameterizedType)) throw new AssertionError("tv");
        ParameterizedType pt = (ParameterizedType) Test.class.getField("f").getGenericType();
        WildcardType wt = (WildcardType) pt.getActualTypeArguments()[0];
        if (wt.getLowerBounds()[0] != Integer.class) throw new AssertionError("wildcard");
        GenericArrayType gat = (GenericArrayType) Test.class.getField("arr").getGenericType();
        if (gat.getGenericComponentType() != tv) throw new AssertionError("generic array");
        System.out.println("API.REFLECT.GENERICS_METADATA passed");
    }
}
