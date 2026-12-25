import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import jdk.jfr.Category;
import jdk.jfr.Enabled;
import jdk.jfr.Event;
import jdk.jfr.EventType;
import jdk.jfr.FlightRecorder;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.Registered;
import jdk.jfr.StackTrace;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

abstract class TemplateJfrBase extends Event {
    public int baseCode;
}

@Name("conformance.IsolatedJfrLeaf")
@StackTrace(false)
class TemplateJfrLeaf extends TemplateJfrBase {
    public static final EventType TYPE = EventType.getEventType(TemplateJfrLeaf.class);
    public String tag;
}

public class Test {

    static volatile boolean passiveAutoClinitRan = false;
    static volatile boolean passiveUnregClinitRan = false;
    static volatile boolean inClinitSeenInGetEventTypes = false;

    @Name("conformance.RegisterFirstSelfInitEvent")
    @Label("Register First Self Init")
    @Category({"Conformance", "Init"})
    @StackTrace(false)
    @Enabled(false)
    static class RegisterFirstSelfInitEvent extends Event {
        public static final EventType TYPE = EventType.getEventType(RegisterFirstSelfInitEvent.class);
        public final int x;

        RegisterFirstSelfInitEvent(int x) {
            this.x = x;
        }
    }

    @Name("conformance.DirectSelfInitEvent")
    @StackTrace(false)
    @Enabled(false)
    static class DirectSelfInitEvent extends Event {
        public static final EventType TYPE = EventType.getEventType(DirectSelfInitEvent.class);
        public int v;
    }

    static abstract class AbstractMidEvent extends Event {
        public int mid;
    }

    @Name("conformance.DerivedRegisterFirstEvent")
    @StackTrace(false)
    @Enabled(false)
    static class DerivedRegisterFirstEvent extends AbstractMidEvent {
        public static final EventType TYPE = EventType.getEventType(DerivedRegisterFirstEvent.class);
    }

    @Name("conformance.DerivedDirectEvent")
    @StackTrace(false)
    @Enabled(false)
    static class DerivedDirectEvent extends AbstractMidEvent {
        public static final EventType TYPE = EventType.getEventType(DerivedDirectEvent.class);
    }

    @Name("conformance.ConcreteParentEvent")
    @StackTrace(false)
    static class ConcreteParentEvent extends Event {
        public static final EventType TYPE = EventType.getEventType(ConcreteParentEvent.class);
        public int parentVal;
    }

    @Name("conformance.ConcreteChildEvent")
    @StackTrace(false)
    static class ConcreteChildEvent extends ConcreteParentEvent {
        public static final EventType TYPE = EventType.getEventType(ConcreteChildEvent.class);
        public int childVal;
    }

    @Registered(false)
    static abstract class OptOutBaseEvent extends Event {
        public int optOutBase;
    }

    @Name("conformance.InheritsOptOutEvent")
    static class InheritsOptOutEvent extends OptOutBaseEvent {
        static volatile boolean ran = false;

        static {
            ran = true;
        }
    }

    @Name("conformance.OverridesOptOutEvent")
    @Registered(true)
    static class OverridesOptOutEvent extends OptOutBaseEvent {
        public static final EventType TYPE = EventType.getEventType(OverridesOptOutEvent.class);
    }

    @Name("conformance.PassiveAutoEvent")
    static class PassiveAutoEvent extends Event {
        static {
            passiveAutoClinitRan = true;
        }
    }

    @Name("conformance.PassiveUnregEvent")
    @Registered(false)
    static class PassiveUnregEvent extends Event {
        static {
            passiveUnregClinitRan = true;
        }
    }

    @Name("conformance.ClinitQueriesTypesEvent")
    static class ClinitQueriesTypesEvent extends Event {
        public static final EventType TYPE = EventType.getEventType(ClinitQueriesTypesEvent.class);

        static {
            inClinitSeenInGetEventTypes = hasEventType("conformance.ClinitQueriesTypesEvent");
        }
    }

    @Name("conformance.BrokenClinitEvent")
    static class BrokenClinitEvent extends Event {
        static {
            if (true) {
                throw new RuntimeException("intentional clinit failure");
            }
        }
    }

    @Name("conformance.WhileRecordingInitEvent")
    @StackTrace(false)
    static class WhileRecordingInitEvent extends Event {
        public static final EventType TYPE = EventType.getEventType(WhileRecordingInitEvent.class);
        public int seq;
    }

    private static boolean hasEventType(String name) {
        for (EventType type : FlightRecorder.getFlightRecorder().getEventTypes()) {
            if (name.equals(type.getName())) {
                return true;
            }
        }
        return false;
    }

    private static byte[] readClassBytes(ClassLoader loader, String binaryName) throws IOException {
        String resource = binaryName.replace('.', '/') + ".class";
        try (InputStream is = loader.getResourceAsStream(resource)) {
            if (is == null) {
                throw new IOException("Missing resource: " + resource);
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = is.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    private static byte[] replaceAsciiSameLength(byte[] data, String target, String replacement) {
        byte[] src = target.getBytes(StandardCharsets.US_ASCII);
        byte[] dst = replacement.getBytes(StandardCharsets.US_ASCII);
        if (src.length != dst.length) {
            throw new IllegalArgumentException("Replacement length mismatch");
        }
        byte[] copy = data.clone();
        outer:
        for (int i = 0; i <= copy.length - src.length; i++) {
            for (int j = 0; j < src.length; j++) {
                if (copy[i + j] != src[j]) {
                    continue outer;
                }
            }
            System.arraycopy(dst, 0, copy, i, dst.length);
            i += src.length - 1;
        }
        return copy;
    }

    static final class IsolatedEventLoader extends ClassLoader {
        private final byte[] baseBytes;
        private final byte[] leafBytes;

        IsolatedEventLoader(ClassLoader parent, byte[] baseBytes, byte[] leafBytes) {
            super(parent);
            this.baseBytes = baseBytes;
            this.leafBytes = leafBytes;
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            if ("IsolatedJfrBase".equals(name)) {
                return defineClass(name, baseBytes, 0, baseBytes.length);
            }
            if ("IsolatedJfrLeaf".equals(name)) {
                return defineClass(name, leafBytes, 0, leafBytes.length);
            }
            throw new ClassNotFoundException(name);
        }
    }

    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        ClassLoader cl = Test.class.getClassLoader();

        // 1. Passively load uninitialized events before querying getEventTypes() or recording.
        Class.forName("Test$PassiveAutoEvent", false, cl);
        Class.forName("Test$PassiveUnregEvent", false, cl);
        System.out.println("passiveBeforeTypes auto=" + passiveAutoClinitRan
                + " unreg=" + passiveUnregClinitRan
                + " listed=" + hasEventType("conformance.PassiveAutoEvent"));

        // 2. Explicit FlightRecorder.register on uninitialized event whose <clinit> calls
        //    EventType.getEventType(Self.class), plus direct static access and derived events.
        FlightRecorder.register(RegisterFirstSelfInitEvent.class);
        FlightRecorder.register(DerivedRegisterFirstEvent.class);
        System.out.println("selfInit regFirst=" + RegisterFirstSelfInitEvent.TYPE.getName()
                + " direct=" + DirectSelfInitEvent.TYPE.getName()
                + " derivedRegFirst=" + DerivedRegisterFirstEvent.TYPE.getName()
                + " derivedDirect=" + DerivedDirectEvent.TYPE.getName());

        // 3. Concrete child of concrete parent keeps distinct EventType metadata.
        System.out.println("concreteHierarchy parent=" + ConcreteParentEvent.TYPE.getName()
                + " child=" + ConcreteChildEvent.TYPE.getName()
                + " distinct=" + (ConcreteParentEvent.TYPE != ConcreteChildEvent.TYPE));

        // 4. @Registered(false) inheritance vs child @Registered(true) override.
        boolean optOutRan = InheritsOptOutEvent.ran;
        String optOutResult;
        try {
            optOutResult = EventType.getEventType(InheritsOptOutEvent.class).getName();
        } catch (IllegalStateException ex) {
            optOutResult = "IllegalStateException";
        }
        FlightRecorder.register(InheritsOptOutEvent.class);
        System.out.println("optOut ran=" + optOutRan
                + " before=" + optOutResult
                + " after=" + EventType.getEventType(InheritsOptOutEvent.class).getName()
                + " override=" + OverridesOptOutEvent.TYPE.getName());

        // 5. <clinit> querying getEventTypes() does not observe the BeingInitialized class yet.
        System.out.println("inClinitType=" + ClinitQueriesTypesEvent.TYPE.getName()
                + " seenDuringClinit=" + inClinitSeenInGetEventTypes
                + " seenAfterClinit=" + hasEventType("conformance.ClinitQueriesTypesEvent"));

        // 6. Custom ClassLoader defining an indirect Event hierarchy that does not exist on
        //    any classpath, verified for <clinit> auto-registration and live recording.
        byte[] baseBytes = replaceAsciiSameLength(
                readClassBytes(cl, "TemplateJfrBase"),
                "TemplateJfrBase",
                "IsolatedJfrBase");
        byte[] leafBytes = replaceAsciiSameLength(
                replaceAsciiSameLength(
                        readClassBytes(cl, "TemplateJfrLeaf"),
                        "TemplateJfrLeaf",
                        "IsolatedJfrLeaf"),
                "TemplateJfrBase",
                "IsolatedJfrBase");
        IsolatedEventLoader isoLoader = new IsolatedEventLoader(cl, baseBytes, leafBytes);
        Class<? extends Event> isoLeaf =
                (Class<? extends Event>) Class.forName("IsolatedJfrLeaf", true, isoLoader);
        Field isoTypeField = isoLeaf.getField("TYPE");
        isoTypeField.setAccessible(true);
        EventType isoType = (EventType) isoTypeField.get(null);
        System.out.println("customLoader type=" + isoType.getName()
                + " listed=" + hasEventType("conformance.IsolatedJfrLeaf"));

        // 7. Recording active while initializing WhileRecordingInitEvent and emitting custom-loader
        //    and concrete-hierarchy events; passive classes remain uninitialized.
        Path dumpPath = Files.createTempFile("conformance-jfr-init-", ".jfr");
        try {
            try (Recording rec = new Recording()) {
                rec.enable("conformance.WhileRecordingInitEvent");
                rec.enable("conformance.IsolatedJfrLeaf");
                rec.enable("conformance.ConcreteChildEvent");
                rec.start();

                System.out.println("passiveAfterStart auto=" + passiveAutoClinitRan
                        + " unreg=" + passiveUnregClinitRan);

                System.out.println("whileRecType=" + WhileRecordingInitEvent.TYPE.getName());
                WhileRecordingInitEvent wre = new WhileRecordingInitEvent();
                wre.seq = 41;
                wre.commit();

                Constructor<? extends Event> isoCtor = isoLeaf.getDeclaredConstructor();
                isoCtor.setAccessible(true);
                Event isoEvent = isoCtor.newInstance();
                Field baseCodeField = isoLeaf.getField("baseCode");
                baseCodeField.setAccessible(true);
                baseCodeField.setInt(isoEvent, 17);
                Field tagField = isoLeaf.getField("tag");
                tagField.setAccessible(true);
                tagField.set(isoEvent, "custom-loader-ok");
                isoEvent.commit();

                ConcreteChildEvent cce = new ConcreteChildEvent();
                cce.parentVal = 10;
                cce.childVal = 20;
                cce.commit();

                rec.stop();
                rec.dump(dumpPath);
            }

            String wreOut = "none";
            String isoOut = "none";
            String childOut = "none";
            List<RecordedEvent> recorded = RecordingFile.readAllEvents(dumpPath);
            for (RecordedEvent ev : recorded) {
                String name = ev.getEventType().getName();
                if ("conformance.WhileRecordingInitEvent".equals(name)) {
                    wreOut = String.valueOf(ev.getInt("seq"));
                } else if ("conformance.IsolatedJfrLeaf".equals(name)) {
                    isoOut = ev.getInt("baseCode") + ":" + ev.getString("tag");
                } else if ("conformance.ConcreteChildEvent".equals(name)) {
                    childOut = ev.getInt("parentVal") + ":" + ev.getInt("childVal");
                }
            }
            System.out.println("recorded whileRec=" + wreOut
                    + " iso=" + isoOut
                    + " child=" + childOut);
        } finally {
            Files.deleteIfExists(dumpPath);
        }

        // 8. A failed Event <clinit> must not poison subsequent getEventTypes() or recordings.
        String brokenInit;
        try {
            Class.forName("Test$BrokenClinitEvent", true, cl);
            brokenInit = "unexpected";
        } catch (ExceptionInInitializerError err) {
            Throwable cause = err.getCause();
            brokenInit = cause != null ? cause.getClass().getSimpleName() : "no-cause";
        }
        boolean hasBroken = hasEventType("conformance.BrokenClinitEvent");
        try (Recording recAfterBroken = new Recording()) {
            recAfterBroken.start();
            recAfterBroken.stop();
        }
        System.out.println("afterBrokenClinit cause=" + brokenInit
                + " listed=" + hasBroken
                + " recordingOk=true");
    }
}
