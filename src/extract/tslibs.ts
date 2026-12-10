// @ts-nocheck: TypeScript resolves these specifiers to the declaration files themselves; with type "file" they are paths
import { dirname } from "node:path";
/**
 * TypeScript's default library files, imported with type "file" so that `bun build --compile` embeds them: under bun the
 * paths lie in node_modules/typescript/lib, in a compiled binary in its embedded file system (named as in the package by
 * the build's asset naming). The list is every lib.*.d.ts of the pinned typescript.
 */
import lib_decorators from "typescript/lib/lib.decorators.d.ts" with { type: "file" };
import lib_decorators_legacy from "typescript/lib/lib.decorators.legacy.d.ts" with { type: "file" };
import lib_dom_asynciterable from "typescript/lib/lib.dom.asynciterable.d.ts" with { type: "file" };
import lib_dom from "typescript/lib/lib.dom.d.ts" with { type: "file" };
import lib_dom_iterable from "typescript/lib/lib.dom.iterable.d.ts" with { type: "file" };
import lib_es2015_collection from "typescript/lib/lib.es2015.collection.d.ts" with { type: "file" };
import lib_es2015_core from "typescript/lib/lib.es2015.core.d.ts" with { type: "file" };
import lib_es2015 from "typescript/lib/lib.es2015.d.ts" with { type: "file" };
import lib_es2015_generator from "typescript/lib/lib.es2015.generator.d.ts" with { type: "file" };
import lib_es2015_iterable from "typescript/lib/lib.es2015.iterable.d.ts" with { type: "file" };
import lib_es2015_promise from "typescript/lib/lib.es2015.promise.d.ts" with { type: "file" };
import lib_es2015_proxy from "typescript/lib/lib.es2015.proxy.d.ts" with { type: "file" };
import lib_es2015_reflect from "typescript/lib/lib.es2015.reflect.d.ts" with { type: "file" };
import lib_es2015_symbol from "typescript/lib/lib.es2015.symbol.d.ts" with { type: "file" };
import lib_es2015_symbol_wellknown from "typescript/lib/lib.es2015.symbol.wellknown.d.ts" with { type: "file" };
import lib_es2016_array_include from "typescript/lib/lib.es2016.array.include.d.ts" with { type: "file" };
import lib_es2016 from "typescript/lib/lib.es2016.d.ts" with { type: "file" };
import lib_es2016_full from "typescript/lib/lib.es2016.full.d.ts" with { type: "file" };
import lib_es2016_intl from "typescript/lib/lib.es2016.intl.d.ts" with { type: "file" };
import lib_es2017_arraybuffer from "typescript/lib/lib.es2017.arraybuffer.d.ts" with { type: "file" };
import lib_es2017 from "typescript/lib/lib.es2017.d.ts" with { type: "file" };
import lib_es2017_date from "typescript/lib/lib.es2017.date.d.ts" with { type: "file" };
import lib_es2017_full from "typescript/lib/lib.es2017.full.d.ts" with { type: "file" };
import lib_es2017_intl from "typescript/lib/lib.es2017.intl.d.ts" with { type: "file" };
import lib_es2017_object from "typescript/lib/lib.es2017.object.d.ts" with { type: "file" };
import lib_es2017_sharedmemory from "typescript/lib/lib.es2017.sharedmemory.d.ts" with { type: "file" };
import lib_es2017_string from "typescript/lib/lib.es2017.string.d.ts" with { type: "file" };
import lib_es2017_typedarrays from "typescript/lib/lib.es2017.typedarrays.d.ts" with { type: "file" };
import lib_es2018_asyncgenerator from "typescript/lib/lib.es2018.asyncgenerator.d.ts" with { type: "file" };
import lib_es2018_asynciterable from "typescript/lib/lib.es2018.asynciterable.d.ts" with { type: "file" };
import lib_es2018 from "typescript/lib/lib.es2018.d.ts" with { type: "file" };
import lib_es2018_full from "typescript/lib/lib.es2018.full.d.ts" with { type: "file" };
import lib_es2018_intl from "typescript/lib/lib.es2018.intl.d.ts" with { type: "file" };
import lib_es2018_promise from "typescript/lib/lib.es2018.promise.d.ts" with { type: "file" };
import lib_es2018_regexp from "typescript/lib/lib.es2018.regexp.d.ts" with { type: "file" };
import lib_es2019_array from "typescript/lib/lib.es2019.array.d.ts" with { type: "file" };
import lib_es2019 from "typescript/lib/lib.es2019.d.ts" with { type: "file" };
import lib_es2019_full from "typescript/lib/lib.es2019.full.d.ts" with { type: "file" };
import lib_es2019_intl from "typescript/lib/lib.es2019.intl.d.ts" with { type: "file" };
import lib_es2019_object from "typescript/lib/lib.es2019.object.d.ts" with { type: "file" };
import lib_es2019_string from "typescript/lib/lib.es2019.string.d.ts" with { type: "file" };
import lib_es2019_symbol from "typescript/lib/lib.es2019.symbol.d.ts" with { type: "file" };
import lib_es2020_bigint from "typescript/lib/lib.es2020.bigint.d.ts" with { type: "file" };
import lib_es2020 from "typescript/lib/lib.es2020.d.ts" with { type: "file" };
import lib_es2020_date from "typescript/lib/lib.es2020.date.d.ts" with { type: "file" };
import lib_es2020_full from "typescript/lib/lib.es2020.full.d.ts" with { type: "file" };
import lib_es2020_intl from "typescript/lib/lib.es2020.intl.d.ts" with { type: "file" };
import lib_es2020_number from "typescript/lib/lib.es2020.number.d.ts" with { type: "file" };
import lib_es2020_promise from "typescript/lib/lib.es2020.promise.d.ts" with { type: "file" };
import lib_es2020_sharedmemory from "typescript/lib/lib.es2020.sharedmemory.d.ts" with { type: "file" };
import lib_es2020_string from "typescript/lib/lib.es2020.string.d.ts" with { type: "file" };
import lib_es2020_symbol_wellknown from "typescript/lib/lib.es2020.symbol.wellknown.d.ts" with { type: "file" };
import lib_es2021 from "typescript/lib/lib.es2021.d.ts" with { type: "file" };
import lib_es2021_full from "typescript/lib/lib.es2021.full.d.ts" with { type: "file" };
import lib_es2021_intl from "typescript/lib/lib.es2021.intl.d.ts" with { type: "file" };
import lib_es2021_promise from "typescript/lib/lib.es2021.promise.d.ts" with { type: "file" };
import lib_es2021_string from "typescript/lib/lib.es2021.string.d.ts" with { type: "file" };
import lib_es2021_weakref from "typescript/lib/lib.es2021.weakref.d.ts" with { type: "file" };
import lib_es2022_array from "typescript/lib/lib.es2022.array.d.ts" with { type: "file" };
import lib_es2022 from "typescript/lib/lib.es2022.d.ts" with { type: "file" };
import lib_es2022_error from "typescript/lib/lib.es2022.error.d.ts" with { type: "file" };
import lib_es2022_full from "typescript/lib/lib.es2022.full.d.ts" with { type: "file" };
import lib_es2022_intl from "typescript/lib/lib.es2022.intl.d.ts" with { type: "file" };
import lib_es2022_object from "typescript/lib/lib.es2022.object.d.ts" with { type: "file" };
import lib_es2022_regexp from "typescript/lib/lib.es2022.regexp.d.ts" with { type: "file" };
import lib_es2022_string from "typescript/lib/lib.es2022.string.d.ts" with { type: "file" };
import lib_es2023_array from "typescript/lib/lib.es2023.array.d.ts" with { type: "file" };
import lib_es2023_collection from "typescript/lib/lib.es2023.collection.d.ts" with { type: "file" };
import lib_es2023 from "typescript/lib/lib.es2023.d.ts" with { type: "file" };
import lib_es2023_full from "typescript/lib/lib.es2023.full.d.ts" with { type: "file" };
import lib_es2023_intl from "typescript/lib/lib.es2023.intl.d.ts" with { type: "file" };
import lib_es2024_arraybuffer from "typescript/lib/lib.es2024.arraybuffer.d.ts" with { type: "file" };
import lib_es2024_collection from "typescript/lib/lib.es2024.collection.d.ts" with { type: "file" };
import lib_es2024 from "typescript/lib/lib.es2024.d.ts" with { type: "file" };
import lib_es2024_full from "typescript/lib/lib.es2024.full.d.ts" with { type: "file" };
import lib_es2024_object from "typescript/lib/lib.es2024.object.d.ts" with { type: "file" };
import lib_es2024_promise from "typescript/lib/lib.es2024.promise.d.ts" with { type: "file" };
import lib_es2024_regexp from "typescript/lib/lib.es2024.regexp.d.ts" with { type: "file" };
import lib_es2024_sharedmemory from "typescript/lib/lib.es2024.sharedmemory.d.ts" with { type: "file" };
import lib_es2024_string from "typescript/lib/lib.es2024.string.d.ts" with { type: "file" };
import lib_es5 from "typescript/lib/lib.es5.d.ts" with { type: "file" };
import lib_es6 from "typescript/lib/lib.es6.d.ts" with { type: "file" };
import lib_esnext_array from "typescript/lib/lib.esnext.array.d.ts" with { type: "file" };
import lib_esnext_collection from "typescript/lib/lib.esnext.collection.d.ts" with { type: "file" };
import lib_esnext from "typescript/lib/lib.esnext.d.ts" with { type: "file" };
import lib_esnext_decorators from "typescript/lib/lib.esnext.decorators.d.ts" with { type: "file" };
import lib_esnext_disposable from "typescript/lib/lib.esnext.disposable.d.ts" with { type: "file" };
import lib_esnext_error from "typescript/lib/lib.esnext.error.d.ts" with { type: "file" };
import lib_esnext_float16 from "typescript/lib/lib.esnext.float16.d.ts" with { type: "file" };
import lib_esnext_full from "typescript/lib/lib.esnext.full.d.ts" with { type: "file" };
import lib_esnext_intl from "typescript/lib/lib.esnext.intl.d.ts" with { type: "file" };
import lib_esnext_iterator from "typescript/lib/lib.esnext.iterator.d.ts" with { type: "file" };
import lib_esnext_promise from "typescript/lib/lib.esnext.promise.d.ts" with { type: "file" };
import lib_esnext_sharedmemory from "typescript/lib/lib.esnext.sharedmemory.d.ts" with { type: "file" };
import lib_scripthost from "typescript/lib/lib.scripthost.d.ts" with { type: "file" };
import lib_webworker_asynciterable from "typescript/lib/lib.webworker.asynciterable.d.ts" with { type: "file" };
import lib_webworker from "typescript/lib/lib.webworker.d.ts" with { type: "file" };
import lib_webworker_importscripts from "typescript/lib/lib.webworker.importscripts.d.ts" with { type: "file" };
import lib_webworker_iterable from "typescript/lib/lib.webworker.iterable.d.ts" with { type: "file" };

export const TS_LIBS: readonly string[] = [
  lib_decorators,
  lib_decorators_legacy,
  lib_dom_asynciterable,
  lib_dom,
  lib_dom_iterable,
  lib_es2015_collection,
  lib_es2015_core,
  lib_es2015,
  lib_es2015_generator,
  lib_es2015_iterable,
  lib_es2015_promise,
  lib_es2015_proxy,
  lib_es2015_reflect,
  lib_es2015_symbol,
  lib_es2015_symbol_wellknown,
  lib_es2016_array_include,
  lib_es2016,
  lib_es2016_full,
  lib_es2016_intl,
  lib_es2017_arraybuffer,
  lib_es2017,
  lib_es2017_date,
  lib_es2017_full,
  lib_es2017_intl,
  lib_es2017_object,
  lib_es2017_sharedmemory,
  lib_es2017_string,
  lib_es2017_typedarrays,
  lib_es2018_asyncgenerator,
  lib_es2018_asynciterable,
  lib_es2018,
  lib_es2018_full,
  lib_es2018_intl,
  lib_es2018_promise,
  lib_es2018_regexp,
  lib_es2019_array,
  lib_es2019,
  lib_es2019_full,
  lib_es2019_intl,
  lib_es2019_object,
  lib_es2019_string,
  lib_es2019_symbol,
  lib_es2020_bigint,
  lib_es2020,
  lib_es2020_date,
  lib_es2020_full,
  lib_es2020_intl,
  lib_es2020_number,
  lib_es2020_promise,
  lib_es2020_sharedmemory,
  lib_es2020_string,
  lib_es2020_symbol_wellknown,
  lib_es2021,
  lib_es2021_full,
  lib_es2021_intl,
  lib_es2021_promise,
  lib_es2021_string,
  lib_es2021_weakref,
  lib_es2022_array,
  lib_es2022,
  lib_es2022_error,
  lib_es2022_full,
  lib_es2022_intl,
  lib_es2022_object,
  lib_es2022_regexp,
  lib_es2022_string,
  lib_es2023_array,
  lib_es2023_collection,
  lib_es2023,
  lib_es2023_full,
  lib_es2023_intl,
  lib_es2024_arraybuffer,
  lib_es2024_collection,
  lib_es2024,
  lib_es2024_full,
  lib_es2024_object,
  lib_es2024_promise,
  lib_es2024_regexp,
  lib_es2024_sharedmemory,
  lib_es2024_string,
  lib_es5,
  lib_es6,
  lib_esnext_array,
  lib_esnext_collection,
  lib_esnext,
  lib_esnext_decorators,
  lib_esnext_disposable,
  lib_esnext_error,
  lib_esnext_float16,
  lib_esnext_full,
  lib_esnext_intl,
  lib_esnext_iterator,
  lib_esnext_promise,
  lib_esnext_sharedmemory,
  lib_scripthost,
  lib_webworker_asynciterable,
  lib_webworker,
  lib_webworker_importscripts,
  lib_webworker_iterable,
];

/** The directory of the default library files; the compiler host looks up lib.<name>.d.ts there. */
export const TS_LIB_DIR: string = (() => {
  const dirs = new Set(TS_LIBS.map((f) => dirname(f)));
  if (dirs.size !== 1) throw new Error(`TypeScript library files lie in ${dirs.size} directories`);
  return [...dirs][0]!;
})();
