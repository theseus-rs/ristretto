import java.nio.file.Path;
import java.util.Arrays;
import sun.security.pkcs11.wrapper.CK_ATTRIBUTE;
import sun.security.pkcs11.wrapper.CK_C_INITIALIZE_ARGS;
import sun.security.pkcs11.wrapper.CK_MECHANISM;
import sun.security.pkcs11.wrapper.CK_MECHANISM_INFO;
import sun.security.pkcs11.wrapper.PKCS11;
import static sun.security.pkcs11.wrapper.PKCS11Constants.*;

public class NssRecovery {
    private static void check(boolean condition, String label) {
        if (!condition) throw new AssertionError(label);
    }

    public static void main(String[] args) throws Exception {
        Path library = Path.of(System.getProperty("fixture.softoken")).toAbsolutePath();
        CK_C_INITIALIZE_ARGS initArgs = new CK_C_INITIALIZE_ARGS();
        initArgs.flags = CKF_OS_LOCKING_OK;
        initArgs.pReserved = "configdir='' certPrefix='' keyPrefix='' secmod='' flags=readOnly,noCertDB,noModDB,forceOpen,optimizeSpace ";
        PKCS11 token = PKCS11.getInstance(library.toString(), "C_GetFunctionList", initArgs, false);
        long slot = token.C_GetSlotList(true)[0];
        CK_MECHANISM_INFO info = token.C_GetMechanismInfo(slot, CKM_RSA_PKCS);
        check((info.flags & (CKF_SIGN_RECOVER | CKF_VERIFY_RECOVER)) == (CKF_SIGN_RECOVER | CKF_VERIFY_RECOVER),
                "RSA mechanism with message recovery");
        long session = token.C_OpenSession(slot, CKF_SERIAL_SESSION, null, null);
        try {
            CK_ATTRIBUTE[] pub = {
                    new CK_ATTRIBUTE(CKA_MODULUS_BITS, 2048L),
                    new CK_ATTRIBUTE(CKA_PUBLIC_EXPONENT, new byte[] {1, 0, 1}),
                    new CK_ATTRIBUTE(CKA_TOKEN, false),
                    new CK_ATTRIBUTE(CKA_VERIFY_RECOVER, true)};
            CK_ATTRIBUTE[] priv = {new CK_ATTRIBUTE(CKA_TOKEN, false), new CK_ATTRIBUTE(CKA_SIGN_RECOVER, true)};
            long[] pair = token.C_GenerateKeyPair(session, new CK_MECHANISM(CKM_RSA_PKCS_KEY_PAIR_GEN), pub, priv);
            byte[] data = {42, 1, 2, 3, 5, 8, 13, -1, 55};
            byte[] signature = new byte[260];
            Arrays.fill(signature, (byte) 0x5a);
            CK_MECHANISM mechanism = new CK_MECHANISM(CKM_RSA_PKCS);
            token.C_SignRecoverInit(session, mechanism, pair[1]);
            int signed = token.C_SignRecover(session, data, 1, 7, signature, 2, 256);
            check(signed == 256 && signature[1] == 0x5a && signature[258] == 0x5a, "signature slice");
            token.C_VerifyRecoverInit(session, mechanism, pair[0]);
            byte[] recovered = new byte[32];
            Arrays.fill(recovered, (byte) 0x5a);
            int written = token.C_VerifyRecover(session, signature, 2, signed, recovered, 5, 20);
            check(written == 7 && recovered[4] == 0x5a && recovered[12] == 0x5a, "recovered slice");
            check(Arrays.equals(Arrays.copyOfRange(data, 1, 8), Arrays.copyOfRange(recovered, 5, 12)), "message recovery");
        } finally {
            token.C_CloseSession(session);
        }
        System.out.println("NSS message recovery passed");
    }
}
