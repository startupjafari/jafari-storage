//! Every S3 XML request document (parse, convert, validate).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    storage_s3::fuzzing::xml_bodies(data);
});
