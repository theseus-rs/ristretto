import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import pkga.Base;
import pkga.SamePkg;
import pkgb.SamePkgSibling;
import pkgb.Sub;
import pkgc.GrandSub;
import pkgc.Sibling;
import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    private static final int PUB = ClassBuilder.ACC_PUBLIC;
    private static final int PUB_STATIC = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;

    private static ClassBuilder subclass(String name, String superName) {
        return ClassBuilder.of(name)
            .superClass(superName)
            .withMethod(PUB, "<init>", "()V", 1, 1, c -> c
                .aload(0)
                .invokespecial(superName, "<init>", "()V")
                .returnVoid());
    }

    private static String invokeOutcome(Class<?> cls, Object receiver, String methodName,
            Class<?>[] paramTypes, Object... args) {
        try {
            Method m = cls.getMethod(methodName, paramTypes);
            Object res = m.invoke(receiver, args);
            return "OK:" + res;
        } catch (InvocationTargetException e) {
            return "ERR:" + e.getCause().getClass().getName();
        } catch (Throwable t) {
            return "ERR:" + t.getClass().getName();
        }
    }

    private static String instantiateAndInvoke(MemoryLoader loader, String className,
            String methodName, Class<?>[] paramTypes, Object... args) {
        try {
            Class<?> cls = loader.loadClass(className);
            Object instance = cls.getDeclaredConstructor().newInstance();
            return invokeOutcome(cls, instance, methodName, paramTypes, args);
        } catch (InvocationTargetException e) {
            return "ERR:" + e.getCause().getClass().getName();
        } catch (Throwable t) {
            return "ERR:" + t.getClass().getName();
        }
    }

    public static void main(String[] args) throws Throwable {
        // Ensure fixture classes are loaded on the application class loader.
        if (Sibling.class.getName().isEmpty() || SamePkgSibling.class.getName().isEmpty()) {
            throw new AssertionError();
        }

        // 1. Valid cross-package subclass and same-package non-subclass accesses (warmed for JIT).
        Sub sub = new Sub();
        Sub otherSub = new Sub();
        GrandSub grand = new GrandSub();
        GrandSub otherGrand = new GrandSub();
        Base base = new Base();
        int sumSub = 0;
        int sumGrand = 0;
        int sumSamePkg = 0;
        int sumStatic = 0;
        for (int i = 0; i < 5000; i++) {
            int d = (i & 3) - 1;
            sumSub += sub.accessSelf(d);
            sumSub += sub.accessSubParam(otherSub, d);
            sumSub += sub.accessGrandSubParam(grand, d);
            sumGrand += grand.accessFromGrandSub(otherGrand, d);
            sumSamePkg += SamePkg.accessInstance(base, d);
            sumSamePkg += SamePkg.accessInstance(sub, d);
            sumSamePkg += SamePkg.accessInstance(grand, d);
            sumStatic += Sub.accessStaticViaBase(d);
            sumStatic += Sub.accessStaticViaSub(d);
            sumStatic += SamePkg.accessStatic(d);
        }
        System.out.println("VALID:" + sumSub + ":" + sumGrand + ":" + sumSamePkg + ":" + sumStatic);

        // 2. Cross-package unrelated class accessing protected fields and methods -> IllegalAccessError.
        byte[] unrelatedBytes = ClassBuilder.of("pkgb/Unrelated")
            .withDefaultConstructor()
            .withMethod(PUB_STATIC, "getField", "(Lpkga/Base;)I", 1, 1, c -> c
                .aload(0)
                .getfield("pkga/Base", "protInt", "I")
                .ireturn())
            .withMethod(PUB_STATIC, "putField", "(Lpkga/Base;I)V", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .putfield("pkga/Base", "protInt", "I")
                .returnVoid())
            .withMethod(PUB_STATIC, "getStatic", "()I", 1, 0, c -> c
                .getstatic("pkga/Base", "protStaticInt", "I")
                .ireturn())
            .withMethod(PUB_STATIC, "putStatic", "(I)V", 1, 1, c -> c
                .iload(0)
                .putstatic("pkga/Base", "protStaticInt", "I")
                .returnVoid())
            .withMethod(PUB_STATIC, "callInstance", "(Lpkga/Base;I)I", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .invokevirtual("pkga/Base", "protMethod", "(I)I")
                .ireturn())
            .withMethod(PUB_STATIC, "callStatic", "(I)I", 1, 1, c -> c
                .iload(0)
                .invokestatic("pkga/Base", "protStaticMethod", "(I)I")
                .ireturn())
            .withMethod(PUB_STATIC, "callWidenedViaBase", "(Lpkga/Base;I)I", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .invokevirtual("pkga/Base", "protWidened", "(I)I")
                .ireturn())
            .build();

        MemoryLoader loader = new MemoryLoader();
        Class<?> unrelated = loader.define("pkgb.Unrelated", unrelatedBytes);
        System.out.println("UNREL_GETFIELD=" + invokeOutcome(unrelated, null, "getField",
            new Class<?>[]{Base.class}, base));
        System.out.println("UNREL_GETFIELD_NULL=" + invokeOutcome(unrelated, null, "getField",
            new Class<?>[]{Base.class}, new Object[]{null}));
        System.out.println("UNREL_PUTFIELD=" + invokeOutcome(unrelated, null, "putField",
            new Class<?>[]{Base.class, int.class}, base, 5));
        System.out.println("UNREL_GETSTATIC=" + invokeOutcome(unrelated, null, "getStatic",
            new Class<?>[0]));
        System.out.println("UNREL_PUTSTATIC=" + invokeOutcome(unrelated, null, "putStatic",
            new Class<?>[]{int.class}, 5));
        System.out.println("UNREL_CALL=" + invokeOutcome(unrelated, null, "callInstance",
            new Class<?>[]{Base.class, int.class}, base, 5));
        System.out.println("UNREL_CALL_NULL=" + invokeOutcome(unrelated, null, "callInstance",
            new Class<?>[]{Base.class, int.class}, null, 5));
        System.out.println("UNREL_CALL_STATIC=" + invokeOutcome(unrelated, null, "callStatic",
            new Class<?>[]{int.class}, 5));
        System.out.println("UNREL_CALL_WIDENED=" + invokeOutcome(unrelated, null, "callWidenedViaBase",
            new Class<?>[]{Base.class, int.class}, sub, 5));

        // 3. Cross-package subclass with sibling symbolic target T (JVMS 5.4.4 T check):
        //    non-static protected members fail with IllegalAccessError even on null receiver;
        //    static protected members succeed because T check applies only to non-static members.
        byte[] subSiblingBytes = subclass("pkgb/SubSiblingAccess", "pkga/Base")
            .withMethod(PUB, "getDiffPkgSiblingNull", "()I", 1, 1, c -> c
                .aconstNull()
                .getfield("pkgc/Sibling", "protInt", "I")
                .ireturn())
            .withMethod(PUB, "putDiffPkgSiblingNull", "()V", 2, 1, c -> c
                .aconstNull()
                .iconst(7)
                .putfield("pkgc/Sibling", "protInt", "I")
                .returnVoid())
            .withMethod(PUB, "callDiffPkgSiblingNull", "()I", 2, 1, c -> c
                .aconstNull()
                .iconst(7)
                .invokevirtual("pkgc/Sibling", "protMethod", "(I)I")
                .ireturn())
            .withMethod(PUB, "getSamePkgSiblingNull", "()I", 1, 1, c -> c
                .aconstNull()
                .getfield("pkgb/SamePkgSibling", "protInt", "I")
                .ireturn())
            .withMethod(PUB, "callSamePkgSiblingNull", "()I", 2, 1, c -> c
                .aconstNull()
                .iconst(7)
                .invokevirtual("pkgb/SamePkgSibling", "protMethod", "(I)I")
                .ireturn())
            .withMethod(PUB, "getStaticSibling", "()I", 1, 1, c -> c
                .getstatic("pkgc/Sibling", "protStaticFinalInt", "I")
                .ireturn())
            .withMethod(PUB, "callStaticSibling", "()I", 1, 1, c -> c
                .iconst(0)
                .invokestatic("pkgc/Sibling", "protStaticMethod", "(I)I")
                .ireturn())
            .build();
        loader.put("pkgb.SubSiblingAccess", subSiblingBytes);
        System.out.println("SIB_DIFF_GETFIELD_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "getDiffPkgSiblingNull", new Class<?>[0]));
        System.out.println("SIB_DIFF_PUTFIELD_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "putDiffPkgSiblingNull", new Class<?>[0]));
        System.out.println("SIB_DIFF_CALL_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "callDiffPkgSiblingNull", new Class<?>[0]));
        System.out.println("SIB_SAME_GETFIELD_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "getSamePkgSiblingNull", new Class<?>[0]));
        System.out.println("SIB_SAME_CALL_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "callSamePkgSiblingNull", new Class<?>[0]));
        System.out.println("SIB_STATIC_FIELD=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "getStaticSibling", new Class<?>[0]));
        System.out.println("SIB_STATIC_METHOD=" + instantiateAndInvoke(loader,
            "pkgb.SubSiblingAccess", "callStaticSibling", new Class<?>[0]));

        // 3b. Sibling in the EXACT same run-time package (same package name AND same defining
        //     class loader) as the caller, while the declaring superclass is in another package.
        //     JVMS 5.4.4 requires T to be a subclass of D, superclass of D, or D itself -- sharing
        //     a run-time package with T does NOT grant access to a member declared in pkga/Base.
        byte[] sameLoaderSiblingBytes = subclass("pkgb/SameLoaderSibling", "pkga/Base").build();
        byte[] sameRuntimePkgCallerBytes = subclass("pkgb/SubSameRuntimePkgSibling", "pkga/Base")
            .withMethod(PUB, "getFieldNull", "()I", 1, 1, c -> c
                .aconstNull()
                .getfield("pkgb/SameLoaderSibling", "protInt", "I")
                .ireturn())
            .withMethod(PUB, "callMethodNull", "()I", 2, 1, c -> c
                .aconstNull()
                .iconst(7)
                .invokevirtual("pkgb/SameLoaderSibling", "protMethod", "(I)I")
                .ireturn())
            .build();
        loader.put("pkgb.SameLoaderSibling", sameLoaderSiblingBytes)
              .put("pkgb.SubSameRuntimePkgSibling", sameRuntimePkgCallerBytes);
        System.out.println("SIB_SAME_RTPKG_GETFIELD_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSameRuntimePkgSibling", "getFieldNull", new Class<?>[0]));
        System.out.println("SIB_SAME_RTPKG_CALL_NULL=" + instantiateAndInvoke(loader,
            "pkgb.SubSameRuntimePkgSibling", "callMethodNull", new Class<?>[0]));

        // 4. Cross-package subclass using superclass symbolic ref T = pkga/Base:
        //    valid when receiver is 'this' (assignable to D); VerifyError when receiver is pkga/Base.
        byte[] subSuperRefValidBytes = subclass("pkgb/SubSuperRefValid", "pkga/Base")
            .withMethod(PUB, "readOwnViaBaseRef", "()I", 1, 1, c -> c
                .aload(0)
                .getfield("pkga/Base", "protFinalInt", "I")
                .ireturn())
            .withMethod(PUB, "callOwnViaBaseRef", "(I)I", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .invokevirtual("pkga/Base", "protMethod", "(I)I")
                .ireturn())
            .build();
        loader.put("pkgb.SubSuperRefValid", subSuperRefValidBytes);
        System.out.println("SUPERREF_OWN_FIELD=" + instantiateAndInvoke(loader,
            "pkgb.SubSuperRefValid", "readOwnViaBaseRef", new Class<?>[0]));
        System.out.println("SUPERREF_OWN_CALL=" + instantiateAndInvoke(loader,
            "pkgb.SubSuperRefValid", "callOwnViaBaseRef", new Class<?>[]{int.class}, 4));

        byte[] badRecvGetField = subclass("pkgb/SubBadRecvGetField", "pkga/Base")
            .withMethod(PUB, "read", "(Lpkga/Base;)I", 1, 2, c -> c
                .aload(1)
                .getfield("pkga/Base", "protInt", "I")
                .ireturn())
            .build();
        byte[] badRecvPutField = subclass("pkgb/SubBadRecvPutField", "pkga/Base")
            .withMethod(PUB, "write", "(Lpkga/Base;I)V", 2, 3, c -> c
                .aload(1)
                .iload(2)
                .putfield("pkga/Base", "protInt", "I")
                .returnVoid())
            .build();
        byte[] badRecvCall = subclass("pkgb/SubBadRecvCall", "pkga/Base")
            .withMethod(PUB, "call", "(Lpkga/Base;I)I", 2, 3, c -> c
                .aload(1)
                .iload(2)
                .invokevirtual("pkga/Base", "protMethod", "(I)I")
                .ireturn())
            .build();
        loader.put("pkgb.SubBadRecvGetField", badRecvGetField)
              .put("pkgb.SubBadRecvPutField", badRecvPutField)
              .put("pkgb.SubBadRecvCall", badRecvCall);
        System.out.println("BADRECV_GETFIELD=" + instantiateAndInvoke(loader,
            "pkgb.SubBadRecvGetField", "read", new Class<?>[]{Base.class}, base));
        System.out.println("BADRECV_PUTFIELD=" + instantiateAndInvoke(loader,
            "pkgb.SubBadRecvPutField", "write", new Class<?>[]{Base.class, int.class}, base, 1));
        System.out.println("BADRECV_CALL=" + instantiateAndInvoke(loader,
            "pkgb.SubBadRecvCall", "call", new Class<?>[]{Base.class, int.class}, base, 1));

        // 5. Cross-package subclass attempting to write inherited protected final field -> IllegalAccessError.
        //    Also a superclass calling a subclass's cross-package protected override directly via
        //    the subclass symbolic ref (declaring class is pkgc/GrandSub, not a superclass of caller).
        byte[] subFinalWriteBytes = subclass("pkgb/SubFinalWrite", "pkga/Base")
            .withMethod(PUB, "mutateFinal", "(I)V", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .putfield("pkgb/SubFinalWrite", "protFinalInt", "I")
                .returnVoid())
            .withMethod(PUB, "callGrandSubDecl", "(Lpkgc/GrandSub;I)I", 2, 3, c -> c
                .aload(1)
                .iload(2)
                .invokevirtual("pkgc/GrandSub", "protOverridden", "(I)I")
                .ireturn())
            .build();
        loader.put("pkgb.SubFinalWrite", subFinalWriteBytes);
        System.out.println("SUB_FINAL_WRITE=" + instantiateAndInvoke(loader,
            "pkgb.SubFinalWrite", "mutateFinal", new Class<?>[]{int.class}, 99));
        System.out.println("SUB_CALL_GRANDSUB_DECL=" + instantiateAndInvoke(loader,
            "pkgb.SubFinalWrite", "callGrandSubDecl", new Class<?>[]{GrandSub.class, int.class}, grand, 4));

        // 6. Same package spelling in a different defining class loader (!same_runtime_package):
        //    non-subclass fails with IllegalAccessError; subclass succeeds on self and fails on sibling.
        MemoryLoader crossLoader = new MemoryLoader();
        byte[] crossUnrelatedBytes = ClassBuilder.of("pkga/CrossLoaderUnrelated")
            .withDefaultConstructor()
            .withMethod(PUB_STATIC, "getField", "(Lpkga/Base;)I", 1, 1, c -> c
                .aload(0)
                .getfield("pkga/Base", "protInt", "I")
                .ireturn())
            .withMethod(PUB_STATIC, "getStatic", "()I", 1, 0, c -> c
                .getstatic("pkga/Base", "protStaticInt", "I")
                .ireturn())
            .withMethod(PUB_STATIC, "callInstance", "(Lpkga/Base;I)I", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .invokevirtual("pkga/Base", "protMethod", "(I)I")
                .ireturn())
            .withMethod(PUB_STATIC, "callStatic", "(I)I", 1, 1, c -> c
                .iload(0)
                .invokestatic("pkga/Base", "protStaticMethod", "(I)I")
                .ireturn())
            .build();
        byte[] crossSubBytes = subclass("pkga/CrossLoaderSub", "pkga/Base")
            .withMethod(PUB, "readOwn", "()I", 1, 1, c -> c
                .aload(0)
                .getfield("pkga/CrossLoaderSub", "protFinalInt", "I")
                .ireturn())
            .withMethod(PUB, "callOwn", "(I)I", 2, 2, c -> c
                .aload(0)
                .iload(1)
                .invokevirtual("pkga/CrossLoaderSub", "protMethod", "(I)I")
                .ireturn())
            .withMethod(PUB, "getSiblingNull", "()I", 1, 1, c -> c
                .aconstNull()
                .getfield("pkgc/Sibling", "protInt", "I")
                .ireturn())
            .build();
        Class<?> crossUnrelated = crossLoader.define("pkga.CrossLoaderUnrelated", crossUnrelatedBytes);
        crossLoader.put("pkga.CrossLoaderSub", crossSubBytes);
        System.out.println("CROSSLOADER_UNREL_FIELD=" + invokeOutcome(crossUnrelated, null, "getField",
            new Class<?>[]{Base.class}, base));
        System.out.println("CROSSLOADER_UNREL_STATIC=" + invokeOutcome(crossUnrelated, null, "getStatic",
            new Class<?>[0]));
        System.out.println("CROSSLOADER_UNREL_CALL=" + invokeOutcome(crossUnrelated, null, "callInstance",
            new Class<?>[]{Base.class, int.class}, base, 1));
        System.out.println("CROSSLOADER_UNREL_STATIC_CALL=" + invokeOutcome(crossUnrelated, null, "callStatic",
            new Class<?>[]{int.class}, 1));
        System.out.println("CROSSLOADER_SUB_OWN_FIELD=" + instantiateAndInvoke(crossLoader,
            "pkga.CrossLoaderSub", "readOwn", new Class<?>[0]));
        System.out.println("CROSSLOADER_SUB_OWN_CALL=" + instantiateAndInvoke(crossLoader,
            "pkga.CrossLoaderSub", "callOwn", new Class<?>[]{int.class}, 4));
        System.out.println("CROSSLOADER_SUB_SIBLING_NULL=" + instantiateAndInvoke(crossLoader,
            "pkga.CrossLoaderSub", "getSiblingNull", new Class<?>[0]));
    }
}
