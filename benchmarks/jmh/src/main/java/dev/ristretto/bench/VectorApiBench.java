package dev.ristretto.bench;

import java.util.concurrent.TimeUnit;
import jdk.incubator.vector.FloatVector;
import jdk.incubator.vector.VectorOperators;
import jdk.incubator.vector.VectorSpecies;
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

@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.NANOSECONDS)
@Warmup(iterations = 3, time = 1)
@Measurement(iterations = 5, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class VectorApiBench {
    private static final VectorSpecies<Float> SPECIES = FloatVector.SPECIES_PREFERRED;
    private static final int LEN = 4096;

    private float[] a;
    private float[] b;
    private float[] out;

    @Setup
    public void setup() {
        a = new float[LEN];
        b = new float[LEN];
        out = new float[LEN];
        for (int i = 0; i < LEN; i++) {
            a[i] = (i % 13) * 0.25f + 1.0f;
            b[i] = (i % 7) * 0.5f - 0.75f;
        }
    }

    @Benchmark
    public float scalarDotProduct() {
        float acc = 0.0f;
        for (int i = 0; i < LEN; i++) {
            acc = Math.fma(a[i], b[i], acc);
        }
        return acc;
    }

    @Benchmark
    public float vectorApiDotProduct() {
        int i = 0;
        int upper = SPECIES.loopBound(LEN);
        FloatVector acc = FloatVector.zero(SPECIES);
        for (; i < upper; i += SPECIES.length()) {
            FloatVector va = FloatVector.fromArray(SPECIES, a, i);
            FloatVector vb = FloatVector.fromArray(SPECIES, b, i);
            acc = va.fma(vb, acc);
        }
        float sum = acc.reduceLanes(VectorOperators.ADD);
        for (; i < LEN; i++) {
            sum = Math.fma(a[i], b[i], sum);
        }
        return sum;
    }

    @Benchmark
    public float[] vectorApiSaxpy() {
        int i = 0;
        int upper = SPECIES.loopBound(LEN);
        FloatVector alpha = FloatVector.broadcast(SPECIES, 2.5f);
        for (; i < upper; i += SPECIES.length()) {
            FloatVector va = FloatVector.fromArray(SPECIES, a, i);
            FloatVector vb = FloatVector.fromArray(SPECIES, b, i);
            va.fma(alpha, vb).intoArray(out, i);
        }
        for (; i < LEN; i++) {
            out[i] = Math.fma(a[i], 2.5f, b[i]);
        }
        return out;
    }
}
