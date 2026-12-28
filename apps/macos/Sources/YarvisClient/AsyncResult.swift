/// Runs a call and hands back its failure as a value, so that one of several
/// reads made side by side can fail without hiding the others.
public func asyncResult<Value: Sendable>(
    _ call: @Sendable () async throws -> Value
) async -> Result<Value, any Error> {
    do { return .success(try await call()) } catch { return .failure(error) }
}
