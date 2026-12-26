package dev.ristretto.bench;

import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.SwitchPoint;
import java.lang.reflect.Method;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.stream.Collectors;
import java.util.stream.IntStream;
import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.Setup;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.Warmup;

/**
 * Core JVM runtime primitive benchmarks (Java 8, 11, 17, 21, and 25 compatible).
 */
@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.NANOSECONDS)
@Warmup(iterations = 3, time = 1)
@Measurement(iterations = 5, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class RuntimePrimitivesBench {
    private static final MethodHandle ADD_MH;
    private static final MethodHandle SWITCH_GUARDED;
    private static final Method REFLECT_ADD;

    static {
        try {
            MethodHandles.Lookup lookup = MethodHandles.lookup();
            ADD_MH = lookup.findStatic(
                RuntimePrimitivesBench.class,
                "addTarget",
                MethodType.methodType(long.class, long.class, long.class)
            );
            SwitchPoint sp = new SwitchPoint();
            SWITCH_GUARDED = sp.guardWithTest(ADD_MH, ADD_MH);
            REFLECT_ADD = RuntimePrimitivesBench.class.getDeclaredMethod("addTarget", long.class, long.class);
        } catch (ReflectiveOperationException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    private long a = 123_456L;
    private long b = 654_321L;
    private BigInteger bigBase;
    private BigInteger bigExp;
    private BigInteger bigMod;
    private Pattern emailPattern;
    private String sampleText;
    private List<Integer> numbers;

    public static long addTarget(long x, long y) {
        return (x * 31L) ^ (y + 7L);
    }

    @Setup
    public void setup() {
        bigBase = new BigInteger("123456789012345678901234567890123456789");
        bigExp = BigInteger.valueOf(65537L);
        bigMod = new BigInteger("987654321098765432109876543210987654321");
        emailPattern = Pattern.compile("[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\\.[a-zA-Z]{2,}");
        sampleText = "contact: dev-team+alerts@ristretto.example.org and backup@jvm.test";
        numbers = IntStream.range(0, 256).boxed().collect(Collectors.toList());
    }

    @Benchmark
    public long methodHandleInvokeExact() throws Throwable {
        return (long) ADD_MH.invokeExact(a, b);
    }

    @Benchmark
    public long switchPointGuardedDispatch() throws Throwable {
        return (long) SWITCH_GUARDED.invokeExact(a, b);
    }

    @Benchmark
    public Object reflectionInvoke() throws Exception {
        return REFLECT_ADD.invoke(null, a, b);
    }

    @Benchmark
    public int streamFilterMapSum() {
        return numbers.stream().filter(n -> (n & 1) == 0).mapToInt(n -> n * 3 + 1).sum();
    }

    @Benchmark
    public BigInteger bigIntegerModPow() {
        return bigBase.modPow(bigExp, bigMod);
    }

    @Benchmark
    public int regexFindCount() {
        Matcher matcher = emailPattern.matcher(sampleText);
        int count = 0;
        while (matcher.find()) count++;
        return count;
    }

    @Benchmark
    public int stringUtf8RoundTrip() {
        byte[] encoded = sampleText.getBytes(StandardCharsets.UTF_8);
        String decoded = new String(encoded, StandardCharsets.UTF_8);
        return decoded.length();
    }
}
