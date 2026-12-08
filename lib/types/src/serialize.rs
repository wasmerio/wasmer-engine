/// Current ABI version. Increment this any time breaking changes are made
/// to the format of the serialized data, or to the ABI between compiled code
/// and the runtime (such as the `VMContext` layout).
///
/// It is stored in every native artifact, and an artifact with another
/// version, or none, fails to load.
pub const ARTIFACT_VERSION: u32 = 31;
