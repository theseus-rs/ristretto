import java.lang.reflect.*;
import java.util.*;
public class Test {
    public record Pair<T>(T first, List<T> rest) {}
    public static void main(String[] args) {
        RecordComponent[] comps = Pair.class.getRecordComponents();
        if (comps.length != 2 || !"first".equals(comps[0].getName()) || !"rest".equals(comps[1].getName())) {
            throw new AssertionError("record components");
        }
        if (!(comps[1].getGenericType() instanceof ParameterizedType)) {
            throw new AssertionError("record component generic signature missing");
        }
        System.out.println("JVMS.4.7.30.NESTED_ATTRIBUTES passed");
    }
}
