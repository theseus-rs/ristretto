import java.lang.classfile.*;
import java.lang.constant.*;
import java.lang.invoke.*;

public class Test {
    public static int condyCalls = 0;
    public static int indyCalls = 0;

    public static String condyBootstrap(MethodHandles.Lookup lookup, String name, Class<?> type, int seed) {
        condyCalls++;
        return name + ":" + (seed * 10);
    }

    public static CallSite indyBootstrap(MethodHandles.Lookup lookup, String name, MethodType type, int offset) throws Throwable {
        indyCalls++;
        MethodHandle target = lookup.findStatic(Test.class, "addWithOffset",
                MethodType.methodType(int.class, int.class, int.class, int.class));
        MethodHandle bound = MethodHandles.insertArguments(target, 2, offset);
        return new ConstantCallSite(bound);
    }

    public static int addWithOffset(int a, int b, int offset) {
        return a + b + offset;
    }

    public static void main(String[] args) throws Throwable {
        ClassDesc self = ClassDesc.of("DynamicInvoker");
        ClassDesc cdTest = ClassDesc.of("Test");

        DirectMethodHandleDesc condyBsm = ConstantDescs.ofConstantBootstrap(
                cdTest, "condyBootstrap", ConstantDescs.CD_String, ConstantDescs.CD_int);
        DynamicConstantDesc<String> condyDesc = DynamicConstantDesc.ofNamed(
                condyBsm, "magic", ConstantDescs.CD_String, 42);

        DirectMethodHandleDesc indyBsm = ConstantDescs.ofCallsiteBootstrap(
                cdTest, "indyBootstrap", ConstantDescs.CD_CallSite, ConstantDescs.CD_int);
        DynamicCallSiteDesc indyDesc = DynamicCallSiteDesc.of(
                indyBsm, "compute",
                MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int, ConstantDescs.CD_int),
                1000);

        byte[] bytes = ClassFile.of().build(self, cb -> {
            cb.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_FINAL);
            cb.withMethodBody("getConst", MethodTypeDesc.of(ConstantDescs.CD_String),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code ->
                    code.loadConstant(condyDesc).areturn());
            cb.withMethodBody("callIndy",
                MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code ->
                    code.iload(0).iload(1).invokedynamic(indyDesc).ireturn());
        });

        System.out.println("VERIFY:" + ClassFile.of().verify(bytes).size());
        Class<?> cls = MethodHandles.lookup().defineClass(bytes);
        var getConst = cls.getMethod("getConst");
        var callIndy = cls.getMethod("callIndy", int.class, int.class);

        String c1 = (String) getConst.invoke(null);
        String c2 = (String) getConst.invoke(null);
        int i1 = (int) callIndy.invoke(null, 15, 27);
        int i2 = (int) callIndy.invoke(null, 100, 200);
        System.out.println("CONDY:" + c1 + "|SAME=" + (c1 == c2) + "|CALLS=" + condyCalls);
        System.out.println("INDY:" + i1 + "," + i2 + "|CALLS=" + indyCalls);
    }
}
