import Foundation
import Testing
@testable import YarvisClient

private let gigabyte: Int64 = 1_000_000_000

private func folder(_ workspace: String, _ reason: String?, _ gb: Int64, path: String) -> BuildFolder {
    BuildFolder(workspaceId: workspace, workspaceName: workspace, cleanReason: reason, path: path, bytes: gb * gigabyte)
}

@Suite struct DiskRulesTests {
    @Test func levelsFollowTheThresholdsAndZeroIsOff() {
        let t = DiskStatus.Thresholds(warningBytes: 100 * gigabyte, criticalBytes: 25 * gigabyte)
        #expect(DiskRules.level(100 * gigabyte, t) == .ok)
        #expect(DiskRules.level(42 * gigabyte, t) == .warning)
        #expect(DiskRules.level(25 * gigabyte, t) == .warning)
        #expect(DiskRules.level(24 * gigabyte, t) == .critical)
        #expect(DiskRules.level(0, .init(warningBytes: 0, criticalBytes: 0)) == .ok)
    }

    @Test func readsAThresholdField() {
        #expect(DiskRules.parseGb("  ", label: "Warn below") == .success(nil))
        #expect(DiskRules.parseGb("0", label: "Warn below") == .success(0))
        #expect(DiskRules.parseGb(" 80 ", label: "Warn below") == .success(80))
        for bad in ["2.5", "-1", "abc", "inf", "1e30"] {
            #expect(DiskRules.parseGb(bad, label: "Warn below") == .failure(SettingsFormError(
                "Warn below: enter a whole number of GB, or leave it blank for the default.")))
        }
    }

    @Test func trimsTheCargoFolderAndReadsBlankAsOff() {
        #expect(DiskRules.cargoFolder("") == nil)
        #expect(DiskRules.cargoFolder("  \n ") == nil)
        #expect(DiskRules.cargoFolder("  /a b/target \n") == "/a b/target")
    }

    @Test func aSaveAdoptsOnlyItsOwnFields() {
        var saved = CoreSettings()
        saved.diskWarningFreeGb = 80
        saved.sharedCargoTargetDir = "/saved"
        var typed = DiskRules.Drafts()
        typed.warning = "1"
        typed.critical = "2"
        typed.sharedCargo = "/typed"

        var thresholds = typed
        thresholds.adoptThresholds(saved)
        #expect(thresholds.warning == "80" && thresholds.critical == "" && thresholds.sharedCargo == "/typed")
        var cargo = typed
        cargo.adoptSharedCargo(saved)
        #expect(cargo.warning == "1" && cargo.critical == "2" && cargo.sharedCargo == "/saved")
    }

    @Test func plansOnlyArchivedAndMergedFoldersIncludingUnlistedOnes() {
        var folders = (0..<DiskRules.listedFolders).map { folder("live\($0)", nil, 50, path: "/live\($0)/target") }
        folders += [folder("old", "archived", 20, path: "/old/a/target"),
                    folder("old", "archived", 5, path: "/old/b/target"),
                    folder("done", "merged", 5, path: "/done/target")]
        let plan = DiskRules.CleanPlan(BuildFolderScan(folders: folders))
        #expect(plan.workspaceIds == ["old", "done"])
        #expect(plan.buttonLabel == "Clean 3 build folders of archived or merged workspaces (30.0 GB)")
        #expect(plan.confirmation == "Delete 3 build folders (30.0 GB) from archived or merged workspaces? They are build caches; the next build in that workspace recreates them.")
    }

    @Test func saysWhatWasRemovedAndWhatCouldNotBe() {
        let removed = [SizedFolder(path: "/a", bytes: 30 * gigabyte)]
        #expect(DiskRules.cleanNotice(CleanOutcome(removed: removed, errors: [], freedBytes: 30 * gigabyte))
            == "Removed 1 build folder, freeing 30.0 GB.")
        let partial = CleanOutcome(removed: [], errors: [.init(path: "/b", message: "denied")], freedBytes: 0)
        #expect(DiskRules.cleanNotice(partial) == "Removed 0 build folders, freeing 0.0 GB. 1 couldn't be removed.")
    }
}

@Suite struct DiskRequestTests {
    private func client(_ body: String) -> (YarvisClient, String) {
        let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
        return (YarvisClient(baseURL: base, token: "tok", session: session), id)
    }

    @Test func savesThresholdsWithNullForTheDefault() async throws {
        let (c, id) = client(#"{"diskWarningFreeGb":80,"diskCriticalFreeGb":20,"defaultDiskWarningFreeGb":100,"defaultDiskCriticalFreeGb":25}"#)
        var drafts = DiskRules.Drafts()
        drafts.warning = "80"
        let saved = try await c.saveDiskThresholds(drafts)
        #expect(saved.diskWarningFreeGb == 80 && saved.diskCriticalFreeGb == 20)
        #expect(saved.defaultDiskWarningFreeGb == 100 && saved.defaultDiskCriticalFreeGb == 25)
        drafts.warning = ""
        drafts.critical = "20"
        _ = try await c.saveDiskThresholds(drafts)
        let sent = StubProtocol.recorded(id)
        #expect(sent.map { $0.0.url?.path } == Array(repeating: "/api/core/set_disk_thresholds", count: 2))
        #expect(sent.map { bodyJSON($0.1) } == [.object(["warningGb": .number(80), "criticalGb": .null]),
                                                .object(["warningGb": .null, "criticalGb": .number(20)])])
    }

    @Test func anInvalidThresholdSendsNothing() async throws {
        let (c, id) = client("{}")
        var drafts = DiskRules.Drafts()
        drafts.warning = "80"
        drafts.critical = "2.5"
        await #expect(throws: SettingsFormError("Pause agents below: enter a whole number of GB, or leave it blank for the default.")) {
            _ = try await c.saveDiskThresholds(drafts)
        }
        #expect(StubProtocol.recorded(id).isEmpty)
    }

    @Test func savesTheCargoFolderAndSendsNullToTurnItOff() async throws {
        let (c, id) = client(#"{"sharedCargoTargetDir":"/shared"}"#)
        #expect(try await c.setSharedCargoTargetDir("/shared").sharedCargoTargetDir == "/shared")
        _ = try await c.setSharedCargoTargetDir(nil)
        let sent = StubProtocol.recorded(id)
        #expect(sent.map { $0.0.url?.path } == Array(repeating: "/api/core/set_shared_cargo_target_dir", count: 2))
        #expect(sent.map { bodyJSON($0.1) } == [.object(["value": .string("/shared")]), .object(["value": .null])])
    }

    @Test func aScanSignsOutOnA401() async throws {
        let (session, _) = StubProtocol.session { _, _ in (401, json(#"{"error":"sign in first"}"#)) }
        let lost = Counter()
        let client = YarvisClient(baseURL: base, token: "t", session: session, onUnauthorized: { lost.bump() })
        await #expect(throws: YarvisError.unauthorized) { _ = try await client.scanBuildFolders() }
        #expect(lost.value == 1)
    }

    @Test func readsTheDiskStatus() async throws {
        let (c, id) = client(#"{"volumes":[{"path":"/ws","availableBytes":42000000000,"totalBytes":926000000000}],"thresholds":{"warningBytes":100000000000,"criticalBytes":25000000000},"level":"warning"}"#)
        let status = try await c.diskStatus()
        #expect(status.volumes.map(\.availableBytes) == [42 * gigabyte])
        let (req, _) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/workspaces/disk")
        #expect(req.timeoutInterval == 60)
    }

    @Test func readsWhichScannedFoldersCanBeCleaned() async throws {
        let (c, _) = client(#"{"folders":[{"workspaceId":"old","workspaceName":"Old","cleanReason":"archived","path":"/old/target","bytes":2},{"workspaceId":"w","workspaceName":"Live","cleanReason":null,"path":"/ws/target","bytes":1}],"sharedCargoTarget":{"path":"/shared","bytes":3}}"#)
        let scan = try await c.scanBuildFolders()
        #expect(scan.sharedCargoTarget == SizedFolder(path: "/shared", bytes: 3))
        #expect(DiskRules.CleanPlan(scan).workspaceIds == ["old"])
    }

    @Test func scansAndReadsAnUnmarkedFolder() async throws {
        let (c, id) = client(#"{"folders":[{"workspaceId":"w","workspaceName":"Live","workspaceStatus":"active","cleanReason":null,"path":"/ws/target","kind":"cargo","bytes":1}],"sharedCargoTarget":null}"#)
        let scan = try await c.scanBuildFolders()
        #expect(scan.folders.first?.cleanReason == nil && scan.sharedCargoTarget == nil)
        let (req, _) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/workspaces/disk/build-folders")
        #expect(req.timeoutInterval == 10 * 60)
    }

    @Test func cleansTheAskedWorkspaces() async throws {
        let (c, id) = client(#"{"removed":[{"path":"/a","bytes":1}],"skipped":[],"errors":[{"path":"/b","message":"denied"}],"freedBytes":1}"#)
        let outcome = try await c.cleanBuildFolders(workspaceIds: ["old", "done"])
        #expect(outcome.errors.map(\.path) == ["/b"])
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "POST" && req.url?.path == "/api/sidecar/api/workspaces/disk/build-folders/clean")
        #expect(req.timeoutInterval == 10 * 60)
        #expect(bodyJSON(body) == .object(["workspaceIds": .array([.string("old"), .string("done")])]))
    }

    private static let cleaned = #"{"removed":[{"path":"/a","bytes":1}],"skipped":[],"errors":[],"freedBytes":1}"#
    private let plan = DiskRules.CleanPlan(BuildFolderScan(folders: [folder("old", "archived", 1, path: "/a")]))

    @Test func aCleanupScansAgain() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            (200, json(req.httpMethod == "POST" ? Self.cleaned : #"{"folders":[],"sharedCargoTarget":null}"#))
        }
        let sentBefore = Counter()
        let (outcome, scan) = try await YarvisClient(baseURL: base, token: "t", session: session).cleanAndRescan(plan) {
            for _ in StubProtocol.recorded(id) { sentBefore.bump() }
        }
        #expect(outcome.freedBytes == 1 && scan == BuildFolderScan(folders: []))
        #expect(sentBefore.value == 1, "onCleaned runs after the clean and before the rescan")
        let sent = StubProtocol.recorded(id)
        #expect(sent.map { $0.0.httpMethod } == ["POST", "GET"])
        #expect(bodyJSON(try #require(sent.first).1) == .object(["workspaceIds": .array([.string("old")])]))
    }

    @Test func aFailedCleanupThrowsWithoutScanning() async throws {
        let (session, id) = StubProtocol.session { _, _ in (500, json(#"{"error":"boom"}"#)) }
        let cleaned = Counter()
        await #expect(throws: YarvisError.self) {
            _ = try await YarvisClient(baseURL: base, token: "t", session: session).cleanAndRescan(plan) { cleaned.bump() }
        }
        #expect(cleaned.value == 0)
        #expect(StubProtocol.recorded(id).map { $0.0.httpMethod } == ["POST"])
    }

    @Test func aFailedRescanStillSaysWhatWasRemoved() async throws {
        let (session, _) = StubProtocol.session { req, _ in
            req.httpMethod == "POST" ? (200, json(Self.cleaned)) : (500, json(#"{"error":"boom"}"#))
        }
        let (outcome, scan) = try await YarvisClient(baseURL: base, token: "t", session: session).cleanAndRescan(plan) {}
        #expect(outcome.removed.map(\.path) == ["/a"] && scan == nil)
    }
}
