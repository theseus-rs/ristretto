import java.lang.classfile.*;
import java.lang.classfile.instruction.OperatorInstruction;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        // Build a class whose compute(int, int) adds its arguments, then transform IADD -> IMUL!
        ClassDesc origName = ClassDesc.of("OpTarget");
        byte[] orig = ClassFile.of().build(origName, cb ->
            cb.withMethodBody("compute", MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                code -> code.iload(0).iload(1).iadd().ireturn()));

        ClassFile cf = ClassFile.of();
        ClassModel model = cf.parse(orig);
        CodeTransform addToMul = (builder, elem) -> {
            if (elem instanceof OperatorInstruction op && op.opcode() == Opcode.IADD) {
                builder.imul();
            } else {
                builder.with(elem);
            }
        };
        byte[] transformed = cf.transformClass(model, ClassTransform.transformingMethodBodies(addToMul));

        Class<?> origCls = new MemoryLoader().define("OpTarget", orig);
        Class<?> transCls = new MemoryLoader().define("OpTarget", transformed);
        Checks.assertEquals(((Integer) origCls.getMethod("compute", int.class, int.class).invoke(null, 6, 7)).intValue(), 13, "original add");
        Checks.assertEquals(((Integer) transCls.getMethod("compute", int.class, int.class).invoke(null, 6, 7)).intValue(), 42, "transformed mul");

        System.out.println("API.CLASSFILE.TRANSFORM_BYTECODE passed");
    }
}
