//! TypeScript 5.9.3's accepted names in diagnostic order. Use tsrs's declarations for shared
//! options, not its case-insensitive lookup or the newer compiler's accepted vocabulary.
use skim_core::js::Value;
use std::sync::LazyLock;
use tsrs_tsoptions::{
    CommandLineOption as Opt, CommandLineOptionKind as Ty, CompilerOptionsValue as C,
    OPTIONS_DECLARATIONS,
};

pub(super) const fn opt(name: &'static str, kind: Ty) -> Opt {
    Opt {
        name,
        kind,
        ..Opt::DEFAULT
    }
}

const COMMON: &str =
    "help watch preserveWatchOutput listFiles explainFiles listEmittedFiles pretty traceResolution
diagnostics extendedDiagnostics generateCpuProfile generateTrace incremental declaration
declarationMap emitDeclarationOnly sourceMap inlineSourceMap noCheck noEmit
assumeChangesOnlyAffectDirectDependencies locale";
const COMPILER_ONLY: &str = "all version init project showConfig listFilesOnly target module lib allowJs checkJs jsx outFile
outDir rootDir composite tsBuildInfoFile removeComments importHelpers importsNotUsedAsValues
downlevelIteration isolatedModules verbatimModuleSyntax isolatedDeclarations erasableSyntaxOnly
libReplacement strict noImplicitAny strictNullChecks strictFunctionTypes strictBindCallApply
strictPropertyInitialization strictBuiltinIteratorReturn noImplicitThis
useUnknownInCatchVariables alwaysStrict noUnusedLocals noUnusedParameters
exactOptionalPropertyTypes noImplicitReturns noFallthroughCasesInSwitch
noUncheckedIndexedAccess noImplicitOverride noPropertyAccessFromIndexSignature moduleResolution
baseUrl paths rootDirs typeRoots types allowSyntheticDefaultImports esModuleInterop
preserveSymlinks allowUmdGlobalAccess moduleSuffixes allowImportingTsExtensions
rewriteRelativeImportExtensions resolvePackageJsonExports resolvePackageJsonImports
customConditions noUncheckedSideEffectImports sourceRoot mapRoot inlineSources
experimentalDecorators emitDecoratorMetadata jsxFactory jsxFragmentFactory jsxImportSource
resolveJsonModule allowArbitraryExtensions out reactNamespace skipDefaultLibCheck charset
emitBOM newLine noErrorTruncation noLib noResolve stripInternal disableSizeLimit
disableSourceOfProjectReferenceRedirect disableSolutionSearching disableReferencedProjectLoad
noImplicitUseStrict noEmitHelpers noEmitOnError preserveConstEnums declarationDir skipLibCheck
allowUnusedLabels allowUnreachableCode suppressExcessPropertyErrors
suppressImplicitAnyIndexErrors forceConsistentCasingInFileNames maxNodeModuleJsDepth
noStrictGenericChecks useDefineForClassFields preserveValueImports keyofStringsOnly plugins
moduleDetection ignoreDeprecations";

pub(super) fn build_option(name: &str) -> bool {
    COMMON
        .split_ascii_whitespace()
        .chain([
            "build",
            "verbose",
            "dry",
            "force",
            "clean",
            "stopBuildOnErrors",
        ])
        .any(|k| k.eq_ignore_ascii_case(name))
}

pub(super) fn compiler_only(name: &str) -> bool {
    COMPILER_ONLY.split_ascii_whitespace().any(|k| k == name)
}

// Accepted by TS5 even though the current compiler has no corresponding field.
static REMOVED: &[Opt] = &[
    opt("importsNotUsedAsValues", Ty::Enum),
    opt("out", Ty::String),
    opt("charset", Ty::String),
    opt("noImplicitUseStrict", Ty::Boolean),
    opt("suppressExcessPropertyErrors", Ty::Boolean),
    opt("suppressImplicitAnyIndexErrors", Ty::Boolean),
    opt("noStrictGenericChecks", Ty::Boolean),
    opt("preserveValueImports", Ty::Boolean),
    opt("keyofStringsOnly", Ty::Boolean),
];

pub(super) static COMPILER: LazyLock<Vec<&Opt>> = LazyLock::new(|| {
    COMMON
        .split_ascii_whitespace()
        .chain(COMPILER_ONLY.split_ascii_whitespace())
        .map(|name| {
            OPTIONS_DECLARATIONS
                .iter()
                .copied()
                .chain(REMOVED)
                .find(|o| o.name == name)
                .unwrap_or_else(|| panic!("missing compiler declaration: {name}"))
        })
        .collect()
});

pub(super) static TYPE_ACQUISITION: &[&Opt] = &[
    &opt("enable", Ty::Boolean),
    &opt("include", Ty::List),
    &opt("exclude", Ty::List),
    &opt("disableFilenameBasedTypeAcquisition", Ty::Boolean),
];
pub(super) static WATCH: &[&Opt] = &[
    &opt("watchFile", Ty::Enum),
    &opt("watchDirectory", Ty::Enum),
    &opt("fallbackPolling", Ty::Enum),
    &opt("synchronousWatchDirectory", Ty::Boolean),
    &opt("excludeDirectories", Ty::List),
    &opt("excludeFiles", Ty::List),
];

pub(super) fn element(o: &Opt) -> Option<&'static Opt> {
    static DIR: Opt = Opt {
        is_file_path: true,
        name: "excludeDirectory",
        ..Opt::DEFAULT
    };
    static FILE: Opt = Opt {
        is_file_path: true,
        name: "excludeFile",
        ..Opt::DEFAULT
    };
    static SUFFIX: Opt = opt("suffix", Ty::String);
    match o.name {
        "excludeDirectories" => Some(&DIR),
        "excludeFiles" => Some(&FILE),
        "moduleSuffixes" => Some(&SUFFIX),
        _ => o.elements(),
    }
}

const LIBS: &str =
    "es5 es6 es2015 es7 es2016 es2017 es2018 es2019 es2020 es2021 es2022 es2023 es2024 esnext dom
dom.iterable dom.asynciterable webworker webworker.importscripts webworker.iterable
webworker.asynciterable scripthost es2015.core es2015.collection es2015.generator
es2015.iterable es2015.promise es2015.proxy es2015.reflect es2015.symbol
es2015.symbol.wellknown es2016.array.include es2016.intl es2017.arraybuffer es2017.date
es2017.object es2017.sharedmemory es2017.string es2017.intl es2017.typedarrays
es2018.asyncgenerator es2018.asynciterable es2018.intl es2018.promise es2018.regexp
es2019.array es2019.object es2019.string es2019.symbol es2019.intl es2020.bigint es2020.date
es2020.promise es2020.sharedmemory es2020.string es2020.symbol.wellknown es2020.intl
es2020.number es2021.promise es2021.string es2021.weakref es2021.intl es2022.array es2022.error
es2022.intl es2022.object es2022.string es2022.regexp es2023.array es2023.collection
es2023.intl es2024.arraybuffer es2024.collection es2024.object es2024.promise es2024.regexp
es2024.sharedmemory es2024.string esnext.array esnext.collection esnext.symbol
esnext.asynciterable esnext.intl esnext.disposable esnext.bigint esnext.string esnext.promise
esnext.weakref esnext.decorators esnext.object esnext.regexp esnext.iterator esnext.float16
esnext.error esnext.sharedmemory decorators decorators.legacy";

// Only the sets or ordering that differ from tsrs. Watch and removed options are validation-only.
fn choices(o: &Opt) -> Option<&'static str> {
    Some(match o.name {
        "lib" => LIBS,
        "target" => {
            "es5 es6 es2015 es2016 es2017 es2018 es2019 es2020 es2021 es2022 es2023 es2024 esnext"
        }
        "moduleResolution" => "node10 classic node16 nodenext bundler",
        "module" => {
            "none commonjs amd system umd es6 es2015 es2020 es2022 esnext node16 node18 node20 nodenext preserve"
        }
        "importsNotUsedAsValues" => "remove preserve error",
        "watchFile" => {
            "fixedpollinginterval prioritypollinginterval dynamicprioritypolling fixedchunksizepolling usefsevents usefseventsonparentdirectory"
        }
        "watchDirectory" => {
            "usefsevents fixedpollinginterval dynamicprioritypolling fixedchunksizepolling"
        }
        "fallbackPolling" => "fixedinterval priorityinterval dynamicpriority fixedchunksize",
        _ => return None,
    })
}

pub(super) fn enum_names(o: &Opt) -> String {
    let keys: Vec<_> = match choices(o) {
        Some(names) => names.split_ascii_whitespace().collect(),
        None => o.enum_map().unwrap().keys().copied().collect(),
    };
    format!("'{}'", keys.join("', '"))
}

pub(super) fn enum_value(o: &Opt, key: &str) -> Option<Value> {
    match (o.name, key) {
        ("target", "es3") | ("module", "none") => return Some(Value::Number(0.0)),
        ("moduleResolution", "node") => (),
        _ => {
            if let Some(names) = choices(o) {
                let i = names.split_ascii_whitespace().position(|n| n == key)?;
                if o.enum_map().is_none() {
                    return Some(Value::Number(i as f64));
                }
            }
        }
    }
    let n = match o.enum_map()?.get(key)? {
        C::String(s) => return Some(Value::String(s.clone())),
        C::ScriptTarget(v) => v.value(),
        C::ModuleKind(v) => v.value(),
        C::ModuleResolutionKind(v) => v.value(),
        C::JsxEmit(v) => v.value(),
        C::ModuleDetectionKind(v) => v.value(),
        C::NewLineKind(v) => v.value(),
        _ => unreachable!("unexpected enum value for {}", o.name),
    };
    Some(Value::Number(f64::from(n)))
}
