import java.lang.classfile.*;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.util.List;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ClassFile cf = ClassFile.of();
        byte[] valid = cf.build(ClassDesc.of("ValidCls"), cb ->
            cb.withMethodBody("id", MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                code -> code.iload(0).ireturn()));

        List<VerifyError> okErrors = cf.verify(valid);
        Checks.assertEquals(okErrors.size(), 0, "valid class produces zero VerifyErrors");

        // Build an invalid classfile (returns int from void method / stack underflow)
        byte[] bad = support.ClassBuilder.of("BadVerify")
            .withMethod(support.ClassBuilder.ACC_PUBLIC | support.ClassBuilder.ACC_STATIC, "broken", "()I", 1, 0,
                c -> c.returnVoid())
            .build();
        List<VerifyError> badErrors = cf.verify(bad);
        Checks.assertTrue(!badErrors.isEmpty(), "malformed bytecode reports VerifyError(s)");

        System.out.println("API.CLASSFILE.VERIFY_API passed");
    }
}
