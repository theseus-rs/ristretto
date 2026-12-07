import java.nio.charset.StandardCharsets;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.Signature;
import java.util.Arrays;
import javax.crypto.KEM;

public class Test {
    public static void main(String[] args) throws Exception {
        // 1. DHKEM over X25519
        KeyPairGenerator xKpg = KeyPairGenerator.getInstance("X25519");
        KeyPair xKp = xKpg.generateKeyPair();
        KEM kem = KEM.getInstance("DHKEM");
        KEM.Encapsulator enc = kem.newEncapsulator(xKp.getPublic());
        KEM.Encapsulated encapsulated = enc.encapsulate();
        KEM.Decapsulator dec = kem.newDecapsulator(xKp.getPrivate());
        byte[] k1 = encapsulated.key().getEncoded();
        byte[] k2 = dec.decapsulate(encapsulated.encapsulation()).getEncoded();
        System.out.println("DHKEM:" + Arrays.equals(k1, k2));

        // 2. ML-KEM-768 (FIPS 203 / JEP 496)
        KeyPairGenerator mlKemKpg = KeyPairGenerator.getInstance("ML-KEM-768");
        KeyPair mlKemKp = mlKemKpg.generateKeyPair();
        KEM mlKem = KEM.getInstance("ML-KEM");
        KEM.Encapsulated mlEnc = mlKem.newEncapsulator(mlKemKp.getPublic()).encapsulate();
        byte[] mlK1 = mlEnc.key().getEncoded();
        byte[] mlK2 = mlKem.newDecapsulator(mlKemKp.getPrivate()).decapsulate(mlEnc.encapsulation()).getEncoded();
        System.out.println("MLKEM:" + (mlK1.length == 32 && Arrays.equals(mlK1, mlK2)));

        // 3. ML-DSA-65 (FIPS 204 / JEP 497)
        KeyPairGenerator mlDsaKpg = KeyPairGenerator.getInstance("ML-DSA-65");
        KeyPair mlDsaKp = mlDsaKpg.generateKeyPair();
        Signature mlDsa = Signature.getInstance("ML-DSA");
        byte[] data = "post-quantum-signature-check".getBytes(StandardCharsets.UTF_8);
        mlDsa.initSign(mlDsaKp.getPrivate());
        mlDsa.update(data);
        byte[] sig = mlDsa.sign();
        mlDsa.initVerify(mlDsaKp.getPublic());
        mlDsa.update(data);
        System.out.println("MLDSA:" + mlDsa.verify(sig));
    }
}
