import java.lang.classfile.*;
import java.lang.classfile.instruction.SwitchCase;
import java.lang.constant.ClassDesc;
import java.lang.constant.ConstantDescs;
import java.lang.constant.MethodTypeDesc;
import java.lang.invoke.MethodHandles;
import java.util.List;

public class Test {
    public static void main(String[] args) throws Throwable {
        ClassDesc self = ClassDesc.of("GeneratedFlow");
        ClassDesc cdList = ClassDesc.of("java.util.List");
        ClassDesc cdArrayList = ClassDesc.of("java.util.ArrayList");
        ClassDesc cdLinkedList = ClassDesc.of("java.util.LinkedList");
        ClassDesc cdArithmetic = ClassDesc.of("java.lang.ArithmeticException");

        byte[] bytes = ClassFile.of().build(self, cb -> {
            cb.withFlags(ClassFile.ACC_PUBLIC | ClassFile.ACC_FINAL);
            cb.withMethodBody(ConstantDescs.INIT_NAME, ConstantDescs.MTD_void, ClassFile.ACC_PUBLIC, code ->
                code.aload(0)
                    .invokespecial(ConstantDescs.CD_Object, ConstantDescs.INIT_NAME, ConstantDescs.MTD_void)
                    .return_()
            );

            // 1. tableswitch + lookupswitch
            cb.withMethodBody("classify", MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code -> {
                    Label l0 = code.newLabel();
                    Label l1 = code.newLabel();
                    Label l2 = code.newLabel();
                    Label lDef = code.newLabel();
                    code.iload(0)
                        .tableswitch(0, 2, lDef, List.of(
                            SwitchCase.of(0, l0),
                            SwitchCase.of(1, l1),
                            SwitchCase.of(2, l2)))
                        .labelBinding(l0).bipush(10).ireturn()
                        .labelBinding(l1).bipush(20).ireturn()
                        .labelBinding(l2).bipush(30).ireturn()
                        .labelBinding(lDef);

                    Label k100 = code.newLabel();
                    Label k500 = code.newLabel();
                    Label kDef = code.newLabel();
                    code.iload(0)
                        .lookupswitch(kDef, List.of(
                            SwitchCase.of(100, k100),
                            SwitchCase.of(500, k500)))
                        .labelBinding(k100).sipush(1000).ireturn()
                        .labelBinding(k500).sipush(5000).ireturn()
                        .labelBinding(kDef).iconst_m1().ireturn();
                });

            // 2. try/catch with ArithmeticException handler
            cb.withMethodBody("safeDiv", MethodTypeDesc.of(ConstantDescs.CD_int, ConstantDescs.CD_int, ConstantDescs.CD_int),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code -> {
                    code.trying(
                        tryBlock -> tryBlock.iload(0).iload(1).idiv().ireturn(),
                        catchBuilder -> catchBuilder.catching(cdArithmetic, catchBlock ->
                            catchBlock.pop().sipush(-999).ireturn())
                    );
                });

            // 3. Branch merge requiring StackMapTable LUB (ArrayList + LinkedList -> List)
            cb.withMethodBody("makeList", MethodTypeDesc.of(cdList, ConstantDescs.CD_boolean),
                ClassFile.ACC_PUBLIC | ClassFile.ACC_STATIC, code -> {
                    Label useLinked = code.newLabel();
                    Label merge = code.newLabel();
                    code.iload(0).ifeq(useLinked)
                        .new_(cdArrayList).dup()
                        .invokespecial(cdArrayList, ConstantDescs.INIT_NAME, ConstantDescs.MTD_void)
                        .astore(1)
                        .goto_(merge)
                        .labelBinding(useLinked)
                        .new_(cdLinkedList).dup()
                        .invokespecial(cdLinkedList, ConstantDescs.INIT_NAME, ConstantDescs.MTD_void)
                        .astore(1)
                        .labelBinding(merge)
                        .aload(1)
                        .ldc("item")
                        .invokeinterface(cdList, "add", MethodTypeDesc.of(ConstantDescs.CD_boolean, ConstantDescs.CD_Object))
                        .pop()
                        .aload(1)
                        .areturn();
                });
        });

        List<VerifyError> errs = ClassFile.of().verify(bytes);
        System.out.println("VERIFY_ERRORS:" + errs.size());

        Class<?> cls = MethodHandles.lookup().defineClass(bytes);
        var classify = cls.getMethod("classify", int.class);
        System.out.println("SWITCH:"
                + classify.invoke(null, 0) + ","
                + classify.invoke(null, 1) + ","
                + classify.invoke(null, 2) + ","
                + classify.invoke(null, 100) + ","
                + classify.invoke(null, 500) + ","
                + classify.invoke(null, 77));

        var safeDiv = cls.getMethod("safeDiv", int.class, int.class);
        System.out.println("DIV:" + safeDiv.invoke(null, 42, 6) + "," + safeDiv.invoke(null, 42, 0));

        var makeList = cls.getMethod("makeList", boolean.class);
        List<?> lTrue = (List<?>) makeList.invoke(null, true);
        List<?> lFalse = (List<?>) makeList.invoke(null, false);
        System.out.println("MERGE:" + lTrue.getClass().getSimpleName() + ":" + lTrue
                + "|" + lFalse.getClass().getSimpleName() + ":" + lFalse);
    }
}
