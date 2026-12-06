import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.DirectMethodHandleDesc;
import java.lang.constant.DynamicConstantDesc;
import java.lang.constant.MethodHandleDesc;
import java.lang.constant.MethodTypeDesc;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    public static int add(int a, int b) {
        return a + b;
    }

    public static void main(String[] args) throws Throwable {
        ClassDesc strDesc = ClassDesc.of("java.lang.String");
        System.out.println("STR_DESC:" + strDesc.descriptorString() + "|ARR:" + strDesc.arrayType(2).descriptorString());
        System.out.println("PRIM:" + ConstantDescs.CD_int.isPrimitive() + "|PKG:" + strDesc.packageName());

        MethodTypeDesc mtd = MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int, ConstantDescs.CD_int);
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodType resolvedMt = (MethodType) mtd.resolveConstantDesc(lookup);
        System.out.println("MT:" + resolvedMt.toMethodDescriptorString());

        DirectMethodHandleDesc mhd = MethodHandleDesc.ofMethod(
                DirectMethodHandleDesc.Kind.STATIC,
                ClassDesc.of("Test"),
                "add",
                mtd);
        MethodHandle mh = (MethodHandle) mhd.resolveConstantDesc(lookup);
        System.out.println("MH_SUM:" + (int) mh.invokeExact(19, 23));

        DynamicConstantDesc<Object> nullConst = DynamicConstantDesc.ofNamed(
                ConstantDescs.BSM_NULL_CONSTANT, "_", ConstantDescs.CD_Object);
        System.out.println("CONDY_NULL:" + (nullConst.resolveConstantDesc(lookup) == null));
    }
}
