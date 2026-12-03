import java.lang.reflect.*;
import java.util.*;
import support.Checks;

public class Test {
    static class Holder<T extends Number & Comparable<T>> {
        Map<String, ? extends List<? super Integer>> complexField;
        T[] genericArrayField;
    }

    public static void main(String[] args) throws Exception {
        TypeVariable<?>[] tvs = Holder.class.getTypeParameters();
        Checks.assertEquals(tvs.length, 1, "1 type param");
        Checks.assertEquals(tvs[0].getName(), "T", "type param T");
        Type[] bounds = tvs[0].getBounds();
        Checks.assertEquals(bounds.length, 2, "2 intersection bounds");
        Checks.assertEquals(bounds[0], Number.class, "bound 0 Number");
        Checks.assertTrue(bounds[1] instanceof ParameterizedType, "bound 1 ParameterizedType");

        Field f = Holder.class.getDeclaredField("complexField");
        ParameterizedType mapType = (ParameterizedType) f.getGenericType();
        Checks.assertEquals(mapType.getRawType(), Map.class, "raw Map");
        WildcardType valWild = (WildcardType) mapType.getActualTypeArguments()[1];
        Checks.assertEquals(valWild.getUpperBounds().length, 1, "upper bound");
        ParameterizedType listType = (ParameterizedType) valWild.getUpperBounds()[0];
        WildcardType elemWild = (WildcardType) listType.getActualTypeArguments()[0];
        Checks.assertEquals(elemWild.getLowerBounds().length, 1, "lower bound ? super Integer");
        Checks.assertEquals(elemWild.getLowerBounds()[0], Integer.class, "lower bound Integer");

        Field arrField = Holder.class.getDeclaredField("genericArrayField");
        Checks.assertTrue(arrField.getGenericType() instanceof GenericArrayType, "GenericArrayType");
        GenericArrayType gat = (GenericArrayType) arrField.getGenericType();
        Checks.assertEquals(gat.getGenericComponentType(), tvs[0], "component type T");

        System.out.println("API.REFLECT.GENERIC_SIGNATURES_DEEP passed");
    }
}
