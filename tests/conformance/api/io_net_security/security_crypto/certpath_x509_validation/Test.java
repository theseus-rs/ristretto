import java.io.ByteArrayInputStream;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.cert.CertPath;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.Collections;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

public class Test {
    public static void main(String[] args) throws Exception {
        // Inspect the default JVM truststore certificates via X509TrustManager and CertificateFactory/CertPath.
        TrustManagerFactory tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        tmf.init((KeyStore) null);
        X509TrustManager x509Tm = null;
        for (TrustManager tm : tmf.getTrustManagers()) {
            if (tm instanceof X509TrustManager) {
                x509Tm = (X509TrustManager) tm;
                break;
            }
        }
        if (x509Tm == null) {
            throw new AssertionError("no X509TrustManager");
        }
        X509Certificate[] issuers = x509Tm.getAcceptedIssuers();
        System.out.println("HAS_ISSUERS:" + (issuers.length > 0));

        // Round-trip the first CA certificate through DER encoding, CertificateFactory, and CertPath.
        X509Certificate first = issuers[0];
        byte[] der = first.getEncoded();
        CertificateFactory cf = CertificateFactory.getInstance("X.509");
        X509Certificate reparsed = (X509Certificate) cf.generateCertificate(new ByteArrayInputStream(der));
        System.out.println("ROUNDTRIP_EQ:" + first.equals(reparsed));
        System.out.println("VER_GE_1:" + (reparsed.getVersion() >= 1));
        System.out.println("SIG_ALG_NONEMPTY:" + (!reparsed.getSigAlgName().isEmpty()));

        CertPath path = cf.generateCertPath(Collections.singletonList(reparsed));
        byte[] pkipath = path.getEncoded("PkiPath");
        CertPath decodedPath = cf.generateCertPath(new ByteArrayInputStream(pkipath), "PkiPath");
        System.out.println("CERTPATH_EQ:" + (decodedPath.getCertificates().size() == 1 && path.equals(decodedPath)));
        if (StandardCharsets.UTF_8 == null) {
            throw new AssertionError();
        }
    }
}
