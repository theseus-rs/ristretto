import java.lang.reflect.*;
import java.util.*;
public class Test {
    public Map<String, List<? extends Number>[]> complexField;
    public static void main(String[] args) throws Exception {
        Type t = Test.class.getField("complexField").getGenericType();
        if (!(t instanceof ParameterizedType)) throw new AssertionError("outer parameterized");
        ParameterizedType mapPt = (ParameterizedType) t;
        Type valType = mapPt.getActualTypeArguments()[1];
        if (!(valType instanceof GenericArrayType)) throw new AssertionError("generic array");
        ParameterizedType listPt = (ParameterizedType) ((GenericArrayType) valType).getGenericComponentType();
        WildcardType wc = (WildcardType) listPt.getActualTypeArguments()[0];
        if (wc.getUpperBounds()[0] != Number.class) throw new AssertionError("wildcard upper bound");
        System.out.println("JVMS.4.7.9.1 passed");
    }
}
