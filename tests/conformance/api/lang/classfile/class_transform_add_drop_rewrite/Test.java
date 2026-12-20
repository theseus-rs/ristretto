import java.lang.classfile.*;
import java.lang.classfile.instruction.ReturnInstruction;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.invoke.MethodHandles;

public class Test {
    public static class Target {
        public int obsoleteField = 123;
        public static int obsoleteMethod() {
            return -1;
        }
        public static int compute(int x) {
            return x * 2;
        }
    }

    public static void main(String[] args) throws Throwable {
        byte[] origBytes;
        try (var is = Target.class.getResourceAsStream("Test$Target.class")) {
            origBytes = is.readAllBytes();
        }
        ClassFile cf = ClassFile.of();
        ClassModel orig = cf.parse(origBytes);
        ClassDesc selfDesc = orig.thisClass().asSymbol();

        // Pipeline:
        // 1. Drop obsoleteField and obsoleteMethod
        // 2. Rewrite compute(int) to add +100 before ireturn
        // 3. Append synthetic static method bonus() -> 777
        ClassTransform dropObsolete = ClassTransform.dropping(ce ->
                (ce instanceof FieldModel f && f.fieldName().equalsString("obsoleteField"))
                || (ce instanceof MethodModel m && m.methodName().equalsString("obsoleteMethod")));

        CodeTransform addHundred = (builder, elem) -> {
            if (elem instanceof ReturnInstruction ri && ri.opcode() == Opcode.IRETURN) {
                builder.bipush(100).iadd();
            }
            builder.with(elem);
        };
        ClassTransform rewriteCompute = ClassTransform.transformingMethodBodies(
                m -> m.methodName().equalsString("compute"),
                addHundred);

        ClassTransform addBonus = ClassTransform.endHandler(cb ->
                cb.withMethodBody("bonus", MethodTypeDesc.of(ConstantDescs.CD_int),
                        ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC,
                        code -> code.sipush(777).ireturn()));

        ClassTransform pipeline = dropObsolete.andThen(rewriteCompute).andThen(addBonus);
        byte[] transformed = cf.transformClass(orig, pipeline);

        System.out.println("VERIFY:" + cf.verify(transformed).size());
        ClassModel parsed = cf.parse(transformed);
        System.out.println("HAS_OBS_FIELD:" + parsed.fields().stream().anyMatch(f -> f.fieldName().equalsString("obsoleteField")));
        System.out.println("HAS_OBS_METHOD:" + parsed.methods().stream().anyMatch(m -> m.methodName().equalsString("obsoleteMethod")));
        System.out.println("HAS_BONUS:" + parsed.methods().stream().anyMatch(m -> m.methodName().equalsString("bonus")));

        Class<?> hidden = MethodHandles.lookup()
                .defineHiddenClass(transformed, true)
                .lookupClass();
        int c = (int) hidden.getMethod("compute", int.class).invoke(null, 21);
        int b = (int) hidden.getMethod("bonus").invoke(null);
        System.out.println("EXEC:" + c + "," + b);
        System.out.println("ORIG_UNTOUCHED:" + Target.compute(21) + "," + Target.obsoleteMethod());
    }
}
