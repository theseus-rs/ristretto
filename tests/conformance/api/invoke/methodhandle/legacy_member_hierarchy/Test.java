import java.lang.reflect.Array;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.ArrayList;

// Exercise the legacy JVM entry point used by the JDK's method-handle implementation.
public class Test {
    private static final int IS_METHOD = 0x10000;
    private static final int IS_FIELD = 0x40000;
    private static final int SEARCH_SUPERCLASSES = 0x100000;
    private static final int SEARCH_INTERFACES = 0x200000;

    public static void main(String[] args) throws Exception {
        Class<?> member = Class.forName("java.lang.invoke.MemberName");
        Object results = Array.newInstance(member, 1);
        Constructor<?> blank = member.getDeclaredConstructor();
        blank.setAccessible(true);
        Method declaringClass = member.getDeclaredMethod("getDeclaringClass");
        declaringClass.setAccessible(true);
        Method fieldType = member.getDeclaredMethod("getFieldType");
        fieldType.setAccessible(true);
        Method lookup = Class.forName("java.lang.invoke.MethodHandleNatives").getDeclaredMethod(
                "getMembers", Class.class, String.class, String.class, int.class, Class.class,
                int.class, results.getClass());
        lookup.setAccessible(true);

        for (int flags : new int[] {0, SEARCH_SUPERCLASSES, SEARCH_INTERFACES,
                SEARCH_SUPERCLASSES | SEARCH_INTERFACES}) {
            for (String[] query : new String[][] {
                    {"stream", "()Ljava/util/stream/Stream;"}, {"modCount", "I"}, {"modCount", "J"},
                    {"elementData", "[Ljava/lang/Object;"}}) {
                int kind = query[1].startsWith("(") ? IS_METHOD : IS_FIELD;
                Array.set(results, 0, blank.newInstance());
                int count = (Integer) lookup.invoke(null, ArrayList.class, query[0], query[1],
                        flags | kind, ArrayList.class, 0, results);
                String owner = count == 0 ? "absent"
                        : ((Class<?>) declaringClass.invoke(Array.get(results, 0))).getName();
                if (count > 0 && kind == IS_FIELD) {
                    owner += " " + ((Class<?>) fieldType.invoke(Array.get(results, 0))).getName();
                }
                System.out.println(flags + " " + query[0] + query[1] + " " + count + " " + owner);
            }
        }
    }
}
