import java.lang.invoke.MethodType;
public class Test {
    public static void main(String[] args) {
        MethodType mt = MethodType.methodType(int.class, String.class, long.class);
        if (!"(Ljava/lang/String;J)I".equals(mt.toMethodDescriptorString())) throw new AssertionError("desc");
        MethodType parsed = MethodType.fromMethodDescriptorString("(Ljava/lang/String;J)I", Test.class.getClassLoader());
        if (parsed != mt) throw new AssertionError("interned MethodType");
        if (mt.wrap().returnType() != Integer.class || mt.wrap().unwrap() != mt) throw new AssertionError("wrap/unwrap");
        if (mt.dropParameterTypes(0, 1).parameterCount() != 1) throw new AssertionError("drop");
        if (mt.insertParameterTypes(0, boolean.class).parameterType(0) != boolean.class) throw new AssertionError("insert");
        if (mt.generic().returnType() != Object.class || mt.erase().parameterType(0) != Object.class) throw new AssertionError("generic/erase");
        System.out.println("API.INVOKE.METHOD_TYPE passed");
    }
}
