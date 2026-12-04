import java.lang.classfile.*;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        ClassDesc self = ClassDesc.of("GeneratedMath");
        byte[] bytes = ClassFile.of().build(self, cb -> {
            cb.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_FINAL);
            cb.withMethodBody(ConstantDescs.INIT_NAME, ConstantDescs.MTD_void, ClassFile.ACC_PUBLIC, code -> {
                code.aload(0)
                    .invokespecial(ConstantDescs.CD_Object, ConstantDescs.INIT_NAME, ConstantDescs.MTD_void)
                    .return_();
            });
            cb.withMethodBody("factorial", MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code -> {
                    Label loop = code.newLabel();
                    Label done = code.newLabel();
                    code.iconst_1().istore(1) // acc = 1
                        .labelBinding(loop)
                        .iload(0).iconst_1().if_icmple(done)
                        .iload(1).iload(0).imul().istore(1)
                        .iinc(0, -1)
                        .goto_(loop)
                        .labelBinding(done)
                        .iload(1).ireturn();
                });
        });

        Class<?> cls = new MemoryLoader().define("GeneratedMath", bytes);
        int res = ((Integer) cls.getMethod("factorial", int.class).invoke(null, 6)).intValue();
        Checks.assertEquals(res, 720, "factorial(6) == 720");
        System.out.println("API.CLASSFILE.BUILD_AND_LOAD passed");
    }
}
