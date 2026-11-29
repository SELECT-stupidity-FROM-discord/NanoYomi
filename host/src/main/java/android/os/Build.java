package android.os;

/** Reports a recent Android release, which extensions put in user agents and feature checks. */
public class Build {
    public static final String MODEL = "Pixel 9", MANUFACTURER = "Google", BRAND = "google", PRODUCT = "tokay", DEVICE = "tokay";
    public static final String ID = "BP2A.250605.031", DISPLAY = ID, TYPE = "user", TAGS = "release-keys", HARDWARE = "tokay";
    public static final String FINGERPRINT = "google/tokay/tokay:16/" + ID + "/13578290:user/release-keys";
    public static final String[] SUPPORTED_ABIS = { "arm64-v8a" };
    /** The API-level constants extensions compare against; the JVM host is always current. */
    public static class VERSION_CODES {
        public static final int CUR_DEVELOPMENT = 10000, M = 23, N = 24, N_MR1 = 25, O = 26, O_MR1 = 27, P = 28,
            Q = 29, R = 30, S = 31, S_V2 = 32, TIRAMISU = 33, UPSIDE_DOWN_CAKE = 34, VANILLA_ICE_CREAM = 35;
        private VERSION_CODES() {}
    }
    public static class VERSION {
        public static final String RELEASE = "16";
        public static final int SDK_INT = 36;
    }
}
