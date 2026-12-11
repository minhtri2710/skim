import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

/**
 * Fake credentials for the scanner tests, assembled from harmless parts at runtime so no file in the repository
 * holds a string that a secret scanner (skim's own, GitHub secret scanning, gitleaks) would match.
 */
const b64 = (value: object) => Buffer.from(JSON.stringify(value)).toString("base64url");
const join0 = (...parts: string[]) => parts.join("");

export const FAKE = {
  awsAccessKey: join0("AK", "IA", "IOSFODNN7", "EXAMPLE"),
  githubToken: join0("gh", "p_", "EXAMPLE0".repeat(4), "EXAM"),
  gitlabToken: join0("gl", "pat-", "EXAMPLE".repeat(2), "0".repeat(6)),
  slackToken: join0("xo", "xb-", "0".repeat(12), "-", "EXAMPLE".repeat(2)),
  stripeKey: join0("sk", "_test_", "EXAMPLE0".repeat(3), "0"),
  openaiKey: join0("sk-", "proj-", "EXAMPLE0".repeat(3), "T3Blbk", "FJ", "EXAMPLE0".repeat(3)),
  googleApiKey: join0("AI", "za", "EXAMPLE0".repeat(4), "EXA"),
  jwt: [b64({ alg: "HS256", typ: "JWT" }), b64({ sub: "1234567890", name: "John Doe", iat: 1516239022 }), "EXAMPLE0".repeat(5)].join("."),
  privateKeyBody: "EXAMPLE".repeat(5),
  dbPassword: join0("Xq9#vT2m", "Lp8$wZ4n", "Rk7!"),
  lowEntropy: "a".repeat(20),
  allowlisted: join0("EXAMPLE-allowlisted-", "0Xq9vT2m", "Lp8wZ"),
  databaseUrl: join0("postgres", "://app:", "Xq9vT2m", "Lp8wZ4nRk", "@db.example.com/app"),
  dockerToken: join0("Zt7Qp2Lm", "9Xw4Rk8Vn3Bc"),
  committedEnv: join0("Hk3$pQ8z", "W1mN6vB4xR9t"),
  localEnv: join0("Mn4$kL9p", "Q2wX7zR5vB8t"),
};

const pem = (kind: string) => [`-----BEGIN ${kind}-----`, FAKE.privateKeyBody, `-----END ${kind}-----`];
const file = (lines: string[]) => lines.join("\n") + "\n";
/** key = "value", with key and value kept apart in this source. */
const assign = (key: string, value: string) => `${key} = "${value}"`;

/** The secret-bearing files of the infra fixture, relative to the scanned root; committed to the temp repository. */
export const TRACKED_SECRET_FILES: Record<string, string> = {
  "config/aws.ts": file(["// AWS documentation example credentials", `export const accessKeyId = "${FAKE.awsAccessKey}";`, 'export const region = "us-east-1";']),
  "config/deploy.pem": file(pem(["RSA", "PRIVATE KEY"].join(" "))),
  "config/tokens.ts": file([
    `export const github = "${FAKE.githubToken}";`,
    `export const gitlab = "${FAKE.gitlabToken}";`,
    `export const slack = "${FAKE.slackToken}";`,
    `export const stripe = "${FAKE.stripeKey}";`,
    `export const openai = "${FAKE.openaiKey}";`,
    `export const google = "${FAKE.googleApiKey}";`,
    "// jwt.io documentation example token",
    `export const jwt = "${FAKE.jwt}";`,
    'export const notAKey = "AKIA-not-a-key";',
  ]),
  "config/settings.py": file([
    assign("DB_PASSWORD", FAKE.dbPassword),
    assign("CACHE_TOKEN", FAKE.lowEntropy),
    'API_KEY = os.environ["API_KEY"]',
    assign("TEST_SECRET", FAKE.allowlisted),
  ]),
  "config/not-secrets.py": file([
    assign("AUTH_URL", "https://discord.example.com/api/oauth2/authorize"),
    assign("EMAIL_HOST_PASSWORD", "example-password-here"),
    assign("AUTH_USER", "alice@example.org"),
    assign("ENV_CLIENT_SECRET", "SKIM_OAUTH_CLIENT_SECRET"),
    assign("DATABASE_URL_PASSWORD", FAKE.databaseUrl),
    assign("AUTH_FILE", "playwright/.auth/user.json"),
  ]),
  "docker/Dockerfile": file([
    "FROM node:latest",
    `ENV NODE_ENV=production API_TOKEN=${FAKE.dockerToken}`,
    "ADD https://example.com/install.tar.gz /opt/",
    "RUN curl -fsSL https://example.com/setup.sh | bash",
    'CMD ["node", "server.js"]',
  ]),
  ".env": file([`SESSION_SECRET=${FAKE.committedEnv}`]),
};

/** Written after git add: present on disk but untracked. */
export const UNTRACKED_SECRET_FILES: Record<string, string> = {
  ".env.local": file([`SESSION_SECRET=${FAKE.localEnv}`]),
};

export function writeFiles(root: string, files: Record<string, string>): void {
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
}
