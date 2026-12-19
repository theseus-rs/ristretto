import pa.Base;
import pa.SamePkgCaller;
import pb.Sub;
import pc.AltSub;
import pc.ExtraSub;
import pc.GrandSub;
import pc.Sibling;
import support.ClassBuilder;
import support.CodeBuilder;
import support.MemoryLoader;

public class Test {
    public interface WidenedProbe {
        int probe(boolean trigger, Base receiver, int x);
    }

    public interface SiblingProbe {
        int probeFieldNull(boolean trigger);
        int probeFinalWrite(boolean trigger);
    }

    public static void main(String[] args) throws Throwable {
        if (Sibling.class.getName().isEmpty()) {
            throw new AssertionError();
        }

        Sub sub = new Sub();
        Sub otherSub = new Sub();
        GrandSub grand = new GrandSub();
        GrandSub otherGrand = new GrandSub();

        // Phase 1: Monomorphic warmup -> Tier-1 & Tier-2 JIT inlining + field folding.
        int p1 = 0;
        for (int i = 0; i < 6000; i++) {
            int x = i & 31;
            p1 += sub.hotSelfStep(x);
            p1 += sub.hotParamStep(otherSub, x);
            p1 += sub.hotGrandParamStep(grand, x);
            p1 += grand.hotGrandStep(otherGrand, x);
            p1 += Sub.hotStaticStep(x);
        }

        // Phase 2: Bimorphic cross-package protected dispatch (Sub + GrandSub).
        int p2 = 0;
        for (int i = 0; i < 5000; i++) {
            Sub target = (i & 1) == 0 ? otherSub : grand;
            p2 += sub.hotParamStep(target, i & 31);
        }

        // Phase 3: Late-load pc.LateSub overriding protected leaf() and transform()
        // to force CHA single-target invalidation across packages.
        Sub late = (Sub) Class.forName("pc.LateSub").getDeclaredConstructor().newInstance();
        int p3 = 0;
        for (int i = 0; i < 5000; i++) {
            Sub target = (i & 1) == 0 ? late : sub;
            p3 += sub.hotParamStep(target, i & 31);
            p3 += late.hotSelfStep(i & 31);
        }

        // Phase 4: Megamorphic dispatch (5 concrete subtypes) across packages.
        Sub[] all = new Sub[] { sub, grand, new AltSub(), late, new ExtraSub() };
        int p4 = 0;
        for (int i = 0; i < 5000; i++) {
            p4 += sub.hotParamStep(all[i % all.length], i & 31);
        }

        // Phase 5: Same-package non-subclass hot loops on cross-package subclass receivers.
        Base base = new Base();
        Base[] samePkgTargets = new Base[] { base, sub, grand, late };
        int p5 = 0;
        for (int i = 0; i < 5000; i++) {
            p5 += SamePkgCaller.step(samePkgTargets[i & 3], i & 31);
        }

        // Phase 6: Warm up probe methods into JIT compilation, then trigger protected
        // access violations to verify IllegalAccessError is preserved in compiled frames.
        byte[] widenedProbeBytes = ClassBuilder.of("pd/UnrelatedWidenedProbe")
            .addInterface("Test$WidenedProbe")
            .withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC, "probe", "(ZLpa/Base;I)I", 2, 4, c -> {
                CodeBuilder.Label skip = c.newLabel();
                c.iload(1)
                 .ifeq(skip)
                 .aload(2)
                 .iload(3)
                 .invokevirtual("pa/Base", "widened", "(I)I")
                 .ireturn()
                 .label(skip)
                 .iload(3)
                 .ireturn()
                 .sameFrames(skip);
            })
            .build();
        byte[] siblingProbeBytes = ClassBuilder.of("pb/SubSiblingProbe")
            .superClass("pa/Base")
            .addInterface("Test$SiblingProbe")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1, c -> c
                .aload(0)
                .invokespecial("pa/Base", "<init>", "()V")
                .returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "probeFieldNull", "(Z)I", 1, 2, c -> {
                CodeBuilder.Label skip = c.newLabel();
                c.iload(1)
                 .ifeq(skip)
                 .aconstNull()
                 .getfield("pc/Sibling", "counter", "I")
                 .ireturn()
                 .label(skip)
                 .iconst(1)
                 .ireturn()
                 .sameFrames(skip);
            })
            .withMethod(ClassBuilder.ACC_PUBLIC, "probeFinalWrite", "(Z)I", 2, 2, c -> {
                CodeBuilder.Label skip = c.newLabel();
                c.iload(1)
                 .ifeq(skip)
                 .aload(0)
                 .iconst(2)
                 .putfield("pb/SubSiblingProbe", "factor", "I")
                 .iconst(0)
                 .ireturn()
                 .label(skip)
                 .iconst(1)
                 .ireturn()
                 .sameFrames(skip);
            })
            .build();

        MemoryLoader loader = new MemoryLoader();
        WidenedProbe widenedProbe = (WidenedProbe) loader
            .define("pd.UnrelatedWidenedProbe", widenedProbeBytes)
            .getDeclaredConstructor()
            .newInstance();
        SiblingProbe siblingProbe = (SiblingProbe) loader
            .define("pb.SubSiblingProbe", siblingProbeBytes)
            .getDeclaredConstructor()
            .newInstance();

        int probeWarm = 0;
        for (int i = 0; i < 5000; i++) {
            probeWarm += widenedProbe.probe(false, sub, i & 7);
            probeWarm += siblingProbe.probeFieldNull(false);
            probeWarm += siblingProbe.probeFinalWrite(false);
        }

        int iaeWidened = 0;
        int iaeSibField = 0;
        int iaeFinalWrite = 0;
        for (int i = 0; i < 20; i++) {
            try {
                int unexpected = widenedProbe.probe(true, sub, i);
                throw new AssertionError("expected IllegalAccessError, got " + unexpected);
            } catch (IllegalAccessError expected) {
                iaeWidened++;
            }
            try {
                int unexpected = siblingProbe.probeFieldNull(true);
                throw new AssertionError("expected IllegalAccessError, got " + unexpected);
            } catch (IllegalAccessError expected) {
                iaeSibField++;
            }
            try {
                int unexpected = siblingProbe.probeFinalWrite(true);
                throw new AssertionError("expected IllegalAccessError, got " + unexpected);
            } catch (IllegalAccessError expected) {
                iaeFinalWrite++;
            }
        }

        System.out.println("P1:" + p1 + " P2:" + p2 + " P3:" + p3 + " P4:" + p4 + " P5:" + p5
            + " WARM:" + probeWarm + " IAE:" + iaeWidened + ":" + iaeSibField + ":" + iaeFinalWrite);
    }
}
