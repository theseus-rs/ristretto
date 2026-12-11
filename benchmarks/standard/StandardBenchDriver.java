import jnt.scimark2.Constants;
import jnt.scimark2.FFT;
import jnt.scimark2.LU;
import jnt.scimark2.MonteCarlo;
import jnt.scimark2.Random;
import jnt.scimark2.SOR;
import jnt.scimark2.SparseCompRow;

/**
 * Uniform Java 8 driver for unmodified Are We Fast Yet (AWFY, 14 benchmarks)
 * and NIST SciMark 2.0 (5 numeric kernels). Emits per-iteration JSONL records
 * (capturing both warmup curves and steady-state latency/throughput) and
 * verifies correctness on every benchmark.
 *
 * Usage:
 *   java StandardBenchDriver <benchmark> <warmupIters> <measuredIters> <innerParam>
 */
public final class StandardBenchDriver {
    private static volatile double blackhole;

    private static final class BenchSpec {
        final String name;
        final String suite;
        final String category;

        BenchSpec(final String name, final String suite, final String category) {
            this.name = name;
            this.suite = suite;
            this.category = category;
        }
    }

    public static void main(final String[] args) {
        if (args.length != 4) {
            throw new IllegalArgumentException(
                "expected: <benchmark> <warmupIters> <measuredIters> <innerParam>");
        }
        final String name = args[0];
        final int warmupIters = Integer.parseInt(args[1]);
        final int measuredIters = Integer.parseInt(args[2]);
        final int innerParam = Integer.parseInt(args[3]);
        final int totalIters = warmupIters + measuredIters;

        final BenchSpec spec = resolveSpec(name);
        if ("awfy".equals(spec.suite)) {
            runAwfy(spec, warmupIters, measuredIters, totalIters, innerParam);
        } else {
            runSciMark(spec, warmupIters, measuredIters, totalIters, innerParam);
        }
    }

    private static BenchSpec resolveSpec(final String name) {
        switch (name) {
            case "Bounce":
            case "List":
            case "Mandelbrot":
            case "NBody":
            case "Permute":
            case "Queens":
            case "Sieve":
            case "Storage":
            case "Towers":
                return new BenchSpec(name, "awfy", "awfy-micro");
            case "CD":
            case "DeltaBlue":
            case "Havlak":
            case "Json":
            case "Richards":
                return new BenchSpec(name, "awfy", "awfy-macro");
            case "SciMark_FFT":
            case "SciMark_SOR":
            case "SciMark_MonteCarlo":
            case "SciMark_SparseMatMult":
            case "SciMark_LU":
                return new BenchSpec(name, "scimark2", "scimark2");
            default:
                throw new IllegalArgumentException("Unknown benchmark: " + name);
        }
    }

    private static Benchmark createAwfy(final String name) {
        switch (name) {
            case "Bounce":      return new Bounce();
            case "CD":          return new CD();
            case "DeltaBlue":   return new DeltaBlue();
            case "Havlak":      return new Havlak();
            case "Json":        return new Json();
            case "List":        return new List();
            case "Mandelbrot":  return new Mandelbrot();
            case "NBody":       return new NBody();
            case "Permute":     return new Permute();
            case "Queens":      return new Queens();
            case "Richards":    return new Richards();
            case "Sieve":       return new Sieve();
            case "Storage":     return new Storage();
            case "Towers":      return new Towers();
            default:
                throw new IllegalArgumentException("Unknown AWFY benchmark: " + name);
        }
    }

    private static void runAwfy(
        final BenchSpec spec,
        final int warmupIters,
        final int measuredIters,
        final int totalIters,
        final int innerParam
    ) {
        final Benchmark bench = createAwfy(spec.name);
        for (int iter = 0; iter < totalIters; iter++) {
            final long startNs = System.nanoTime();
            final boolean ok = bench.innerBenchmarkLoop(innerParam);
            final long elapsedNs = System.nanoTime() - startNs;
            if (!ok) {
                throw new RuntimeException(
                    "AWFY verification failed for " + spec.name + " at iteration " + iter);
            }
            emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, innerParam, elapsedNs, -1.0);
        }
        emitSummary(spec, innerParam, warmupIters, measuredIters, 0.0);
    }

    private static void runSciMark(
        final BenchSpec spec,
        final int warmupIters,
        final int measuredIters,
        final int totalIters,
        final int cycles
    ) {
        final Random rng = new Random(Constants.RANDOM_SEED);
        double checksum = 0.0;

        switch (spec.name) {
            case "SciMark_FFT": {
                final int n = Constants.FFT_SIZE;
                final double[] base = randomVector(2 * n, rng);
                final double[] x = new double[2 * n];
                System.arraycopy(base, 0, x, 0, x.length);
                final double flopsPerIter = FFT.num_flops(n) * (double) cycles;
                for (int iter = 0; iter < totalIters; iter++) {
                    final long startNs = System.nanoTime();
                    for (int c = 0; c < cycles; c++) {
                        FFT.transform(x);
                        FFT.inverse(x);
                    }
                    final long elapsedNs = System.nanoTime() - startNs;
                    final double mflops = (flopsPerIter / (Math.max(1L, elapsedNs) * 1.0e-9)) * 1.0e-6;
                    blackhole = x[0];
                    emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, cycles, elapsedNs, mflops);
                }
                final double err = FFT.test(x) / n;
                if (!(err <= 1.0e-10)) {
                    throw new RuntimeException("SciMark_FFT accuracy check failed: err=" + err);
                }
                checksum = x[0];
                break;
            }
            case "SciMark_SOR": {
                final int n = Constants.SOR_SIZE;
                final double[][] g = randomMatrix(n, n, rng);
                final double flopsPerIter = SOR.num_flops(n, n, cycles);
                for (int iter = 0; iter < totalIters; iter++) {
                    final long startNs = System.nanoTime();
                    SOR.execute(1.25, g, cycles);
                    final long elapsedNs = System.nanoTime() - startNs;
                    final double mflops = (flopsPerIter / (Math.max(1L, elapsedNs) * 1.0e-9)) * 1.0e-6;
                    blackhole = g[n / 2][n / 2];
                    emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, cycles, elapsedNs, mflops);
                }
                double sum = 0.0;
                for (int i = 0; i < n; i++) {
                    sum += g[i][i];
                }
                if (Double.isNaN(sum) || Double.isInfinite(sum) || sum == 0.0) {
                    throw new RuntimeException("SciMark_SOR sanity check failed: sum=" + sum);
                }
                checksum = sum;
                break;
            }
            case "SciMark_MonteCarlo": {
                final double flopsPerIter = MonteCarlo.num_flops(cycles);
                double pi = 0.0;
                for (int iter = 0; iter < totalIters; iter++) {
                    final long startNs = System.nanoTime();
                    pi = MonteCarlo.integrate(cycles);
                    final long elapsedNs = System.nanoTime() - startNs;
                    final double mflops = (flopsPerIter / (Math.max(1L, elapsedNs) * 1.0e-9)) * 1.0e-6;
                    blackhole = pi;
                    emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, cycles, elapsedNs, mflops);
                }
                if (cycles >= 1000 && !(pi > 2.8 && pi < 3.5)) {
                    throw new RuntimeException("SciMark_MonteCarlo verification failed: pi=" + pi);
                }
                checksum = pi;
                break;
            }
            case "SciMark_SparseMatMult": {
                final int n = Constants.SPARSE_SIZE_M;
                final int nz = Constants.SPARSE_SIZE_nz;
                final double[] x = randomVector(n, rng);
                final double[] y = new double[n];
                final int nr = nz / n;
                final int anz = nr * n;
                final double[] val = randomVector(anz, rng);
                final int[] col = new int[anz];
                final int[] row = new int[n + 1];
                row[0] = 0;
                for (int r = 0; r < n; r++) {
                    final int rowr = row[r];
                    row[r + 1] = rowr + nr;
                    int step = r / nr;
                    if (step < 1) {
                        step = 1;
                    }
                    for (int i = 0; i < nr; i++) {
                        col[rowr + i] = i * step;
                    }
                }
                final double flopsPerIter = SparseCompRow.num_flops(n, nz, cycles);
                for (int iter = 0; iter < totalIters; iter++) {
                    final long startNs = System.nanoTime();
                    SparseCompRow.matmult(y, val, row, col, x, cycles);
                    final long elapsedNs = System.nanoTime() - startNs;
                    final double mflops = (flopsPerIter / (Math.max(1L, elapsedNs) * 1.0e-9)) * 1.0e-6;
                    blackhole = y[n - 1];
                    emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, cycles, elapsedNs, mflops);
                }
                double sum = 0.0;
                for (int i = 0; i < n; i++) {
                    sum += y[i];
                }
                if (Double.isNaN(sum) || Double.isInfinite(sum) || sum == 0.0) {
                    throw new RuntimeException("SciMark_SparseMatMult sanity check failed: sum=" + sum);
                }
                checksum = sum;
                break;
            }
            case "SciMark_LU": {
                final int n = Constants.LU_SIZE;
                final double[][] a = randomMatrix(n, n, rng);
                final double[][] lu = new double[n][n];
                final int[] pivot = new int[n];
                final double flopsPerIter = LU.num_flops(n) * (double) cycles;
                for (int iter = 0; iter < totalIters; iter++) {
                    final long startNs = System.nanoTime();
                    for (int c = 0; c < cycles; c++) {
                        copyMatrix(lu, a);
                        LU.factor(lu, pivot);
                    }
                    final long elapsedNs = System.nanoTime() - startNs;
                    final double mflops = (flopsPerIter / (Math.max(1L, elapsedNs) * 1.0e-9)) * 1.0e-6;
                    blackhole = lu[n - 1][n - 1];
                    emitIter(spec, iter < warmupIters ? "warmup" : "measured", iter, cycles, elapsedNs, mflops);
                }
                final double[] b = randomVector(n, rng);
                final double[] sol = new double[n];
                System.arraycopy(b, 0, sol, 0, n);
                LU.solve(lu, pivot, sol);
                final double residual = normAbs(b, matvec(a, sol)) / n;
                if (!(residual <= 1.0e-12)) {
                    throw new RuntimeException("SciMark_LU residual check failed: residual=" + residual);
                }
                checksum = sol[0];
                break;
            }
            default:
                throw new IllegalArgumentException("Unknown SciMark2 benchmark: " + spec.name);
        }

        emitSummary(spec, cycles, warmupIters, measuredIters, checksum);
    }

    private static void emitIter(
        final BenchSpec spec,
        final String phase,
        final int iteration,
        final int inner,
        final long elapsedNs,
        final double mflops
    ) {
        final String mflopsJson = mflops >= 0.0 ? String.valueOf(mflops) : "null";
        System.out.println(
            "BENCH_ITER {\"benchmark\":\"" + spec.name
                + "\",\"suite\":\"" + spec.suite
                + "\",\"category\":\"" + spec.category
                + "\",\"phase\":\"" + phase
                + "\",\"iteration\":" + iteration
                + ",\"inner\":" + inner
                + ",\"elapsed_ns\":" + elapsedNs
                + ",\"mflops\":" + mflopsJson
                + "}"
        );
    }

    private static void emitSummary(
        final BenchSpec spec,
        final int inner,
        final int warmupIters,
        final int measuredIters,
        final double checksum
    ) {
        System.out.println(
            "BENCH_SUMMARY {\"benchmark\":\"" + spec.name
                + "\",\"suite\":\"" + spec.suite
                + "\",\"category\":\"" + spec.category
                + "\",\"inner\":" + inner
                + ",\"warmup_iters\":" + warmupIters
                + ",\"measured_iters\":" + measuredIters
                + ",\"verified\":true"
                + ",\"checksum\":" + checksum
                + "}"
        );
    }

    private static double[] randomVector(final int n, final Random rng) {
        final double[] a = new double[n];
        for (int i = 0; i < n; i++) {
            a[i] = rng.nextDouble();
        }
        return a;
    }

    private static double[][] randomMatrix(final int m, final int n, final Random rng) {
        final double[][] a = new double[m][n];
        for (int i = 0; i < m; i++) {
            for (int j = 0; j < n; j++) {
                a[i][j] = rng.nextDouble();
            }
        }
        return a;
    }

    private static void copyMatrix(final double[][] dst, final double[][] src) {
        final int m = src.length;
        final int n = src[0].length;
        final int rem = n & 3;
        for (int i = 0; i < m; i++) {
            final double[] bi = dst[i];
            final double[] ai = src[i];
            for (int j = 0; j < rem; j++) {
                bi[j] = ai[j];
            }
            for (int j = rem; j < n; j += 4) {
                bi[j] = ai[j];
                bi[j + 1] = ai[j + 1];
                bi[j + 2] = ai[j + 2];
                bi[j + 3] = ai[j + 3];
            }
        }
    }

    private static double[] matvec(final double[][] a, final double[] x) {
        final int m = a.length;
        final int n = a[0].length;
        final double[] y = new double[m];
        for (int i = 0; i < m; i++) {
            double sum = 0.0;
            final double[] ai = a[i];
            for (int j = 0; j < n; j++) {
                sum += ai[j] * x[j];
            }
            y[i] = sum;
        }
        return y;
    }

    private static double normAbs(final double[] x, final double[] y) {
        double sum = 0.0;
        for (int i = 0; i < x.length; i++) {
            sum += Math.abs(x[i] - y[i]);
        }
        return sum;
    }
}
