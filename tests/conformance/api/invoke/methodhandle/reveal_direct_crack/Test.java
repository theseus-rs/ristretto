import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandleInfo;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    public int value = 5;

    public static int twice(int x) {
        return x * 2;
    }

    public int add(int x) {
        return value + x;
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lk = MethodHandles.lookup();
        MethodHandle mhStatic = lk.findStatic(Test.class, "twice", MethodType.methodType(int.class, int.class));
        MethodHandle mhVirtual = lk.findVirtual(Test.class, "add", MethodType.methodType(int.class, int.class));
        MethodHandle mhCtor = lk.findConstructor(Test.class, MethodType.methodType(void.class));
        MethodHandle mhGet = lk.findGetter(Test.class, "value", int.class);

        MethodHandleInfo iStatic = lk.revealDirect(mhStatic);
        MethodHandleInfo iVirtual = lk.revealDirect(mhVirtual);
        MethodHandleInfo iCtor = lk.revealDirect(mhCtor);
        MethodHandleInfo iGet = lk.revealDirect(mhGet);

        System.out.println("STATIC:" + MethodHandleInfo.referenceKindToString(iStatic.getReferenceKind()) + ":" + iStatic.getName());
        System.out.println("VIRTUAL:" + MethodHandleInfo.referenceKindToString(iVirtual.getReferenceKind()) + ":" + iVirtual.getName());
        System.out.println("CTOR:" + MethodHandleInfo.referenceKindToString(iCtor.getReferenceKind()) + ":" + iCtor.getName());
        System.out.println("GET:" + MethodHandleInfo.referenceKindToString(iGet.getReferenceKind()) + ":" + iGet.getName());
    }
}
