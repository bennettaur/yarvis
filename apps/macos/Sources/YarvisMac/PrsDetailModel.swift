import Foundation
import Observation
import YarvisClient

/// One PR opened from the PRs page, read straight from its provider: no
/// checkout, unlike a review workspace's PR. Holds what the detail's
/// sections read, so a write in one shows in the others.
@MainActor @Observable
final class PrsDetailModel: PrProviderSource {
    let client: YarvisClient
    private let serverDefaults: ServerDefaults
    let summary: PrSummary
    private(set) var bar: ReviewPrBarModel!

    private(set) var detail = Loaded<PrDetail>() {
        didSet {
            guard detail.value != oldValue.value else { return }
            bar.detailChanged()
            diffCommit.start(files.value, detailHead: detail.value?.headSha)
            if detail.value?.headSha != oldValue.value?.headSha { loadReviewMark() }
        }
    }
    private(set) var stack = Loaded<PrStack?>()
    private(set) var files = Loaded<PrFileSet>() {
        didSet {
            guard files.value != oldValue.value else { return }
            diffCommit.start(files.value, detailHead: detail.value?.headSha)
            let list = files.value?.files ?? []
            fileTree = buildFileTree(list.map(\.filename))
            fileOrder = prFileOrder(list)
            filesByPath = Dictionary(list.map { ($0.filename, $0) }, uniquingKeysWith: { a, _ in a })
            fileDiffs = [:]
            diffGeneration += 1
            openFiles = nil
            seedOpenFiles()
        }
    }
    /// The commit the diff on screen is at, which a push doesn't move.
    private var diffCommit = PrDiffCommit()
    private(set) var loadingLatest = false
    /// Why the PR's latest commits couldn't be loaded.
    private(set) var loadLatestError: String?
    private(set) var reviewMark = Loaded<ProviderReviewMark>()
    /// Azure's patches, read as each file opens.
    private(set) var fileDiffs: [String: Loaded<PrFile>] = [:]
    /// Bumped when `fileDiffs` is emptied, so a patch read for the old file list is dropped.
    private var diffGeneration = 0

    private(set) var fileTree: [FileTreeNode] = []
    private(set) var fileOrder: [String] = []
    private(set) var filesByPath: [String: PrFile] = [:]

    /// Paths marked viewed. Nil until the first read; toggles wait for it.
    private(set) var viewed: Set<String>?
    var viewedError: String?
    private var viewedIntents = ViewedIntents()

    /// The stack drawn while this layer's own read of it loads, so clicking
    /// through a stack doesn't make the section vanish and come back.
    private let heldStack: PrStack?
    private var viewRecorded = false
    /// Why logging this view to the activity feed failed.
    private(set) var recordViewError: String?
    /// Reads this model started itself, by what they read, cancelled when
    /// another PR opens. The detail, stack and files reads go through
    /// `loadInto`, whose generation check drops a late answer instead.
    private var readTasks: [String: Task<Void, Never>] = [:]

    /// Starts a read under `key`, cancelling one still running there.
    private func startRead(_ key: String, _ work: @escaping @MainActor () async -> Void) {
        readTasks[key]?.cancel()
        readTasks[key] = Task { await work() }
    }

    init(client: YarvisClient, server: URL, app: AppModel, summary: PrSummary, heldStack: PrStack? = nil) {
        self.client = client
        serverDefaults = ServerDefaults(server: server)
        self.summary = summary
        self.heldStack = heldStack.flatMap { layerIndex($0, of: summary.ref) != nil ? $0 : nil }
        bar = ReviewPrBarModel(source: self, app: app)
    }

    func stop() {
        bar.stop()
        for task in readTasks.values { task.cancel() }
        readTasks = [:]
    }

    var ref: PrRef { summary.ref }

    /// The detail's title, since a summary built from a stack layer or a
    /// restored place can have none.
    var title: String {
        if let title = detail.value?.title, !title.isEmpty { return title }
        return summary.title
    }

    /// The stack to draw: this layer's own once read, the held one until then.
    var shownStack: PrStack? {
        if let value = stack.value { return value }
        return heldStack
    }

    // MARK: PrProviderSource

    /// The diff's commit, or the detail's until a diff is in.
    var seen: SeenCommits { SeenCommits(headSha: diffCommit.head ?? detail.value?.headSha) }

    /// Says the PR was pushed to since the diff was read, or nil.
    var newCommitsText: String? { diffCommit.newCommitsText(shown: detail.value?.headSha) }
    /// Whether the checks and reviews on screen are for newer commits than the diff.
    var detailIsNewer: Bool { diffCommit.differs(from: detail.value?.headSha) }

    /// Merge takes only the diff's commit, and only when the diff holds every file.
    var mergePin: (head: String?, refusal: String?) { prsMergePin(files.value) }

    func loadDetail(force: Bool = false) {
        let ref = ref
        loadInto(self, \.detail, force: force, client: client) { try await $0.prDetail(ref) }
    }

    func loadStack(force: Bool = false) {
        let ref = ref
        loadInto(self, \.stack, force: force, client: client) { try await $0.prStack(ref) }
    }

    func loadFiles(force: Bool = false) {
        let ref = ref
        loadInto(self, \.files, force: force, client: client) { try await $0.prFiles(ref) }
    }

    /// Needs the head the detail names; does nothing before then.
    func loadReviewMark(force: Bool = true) {
        guard let head = detail.value?.headSha, !head.isEmpty else { return }
        let ref = ref
        loadInto(self, \.reviewMark, force: force, client: client) { try await $0.providerReviewMark(ref, head: head) }
    }

    func invalidateLastReview() { loadReviewMark() }

    /// The poll while the detail is on screen: the detail carries the checks
    /// and reviews, the stack its layers' states. A new head changes neither,
    /// only `newCommitsText`.
    func refreshLive() {
        let ref = ref
        let reading = diffCommit.head
        loadInto(self, \.detail, force: true, client: client) { [self] client in
            await admitPolled(try await client.prDetail(ref), reading: reading)
        }
    }

    /// What to show for a polled detail. `reading` is the diff's commit when
    /// the poll began; if the diff moved on since, the answer is dropped anyway.
    private func admitPolled(_ polled: PrDetail, reading: String?) -> PrDetail {
        guard diffCommit.head == reading, let shown = detail.value else { return polled }
        guard diffCommit.admits(polled: polled.headSha, shown: shown.headSha) else { return shown }
        loadStack(force: true)
        return polled
    }

    func refreshProvider() {
        guard detail.value != nil, files.value != nil else {
            // Something never loaded, so there is no diff to keep in step.
            loadDetail(force: true)
            loadStack(force: true)
            loadFiles(force: true)
            loadViewed()
            return
        }
        // Keeps the diff under a comment being written, and still updates the rest.
        if isWritingComment { refreshLive() } else { loadLatest() }
    }

    private var isWritingComment: Bool { isWritingComment(in: nil) }

    private func isWritingComment(in path: String?) -> Bool {
        ReviewAnnotationStore.of(self).isWriting(in: path, threads: detail.value?.reviewThreads ?? [])
    }

    /// Reads the detail and the files together, so the checks, the diff and
    /// the commit a merge is pinned to move as one.
    func loadLatest() {
        let writing = "Post or cancel the comment you're writing first. Loading the new commits could lose it."
        guard !isWritingComment else {
            loadLatestError = writing
            return
        }
        loadingLatest = true
        loadLatestError = nil
        let ref = ref
        startRead("latest") { [self] in
            do {
                async let detailRead = client.prDetail(ref)
                async let filesRead = client.prFiles(ref)
                let (nextDetail, nextFiles) = try await (detailRead, filesRead)
                guard !Task.isCancelled else { return }
                if isWritingComment { loadLatestError = writing } else { show(nextDetail, nextFiles) }
            } catch {
                if Task.isCancelled { return }
                loadLatestError = error.localizedDescription
            }
            loadingLatest = false
        }
    }

    private func show(_ nextDetail: PrDetail, _ nextFiles: PrFileSet) {
        let before = diffCommit.head
        diffCommit.loaded(nextFiles, detailHead: nextDetail.headSha)
        // Through `loadInto`, so a read still running can't land over these.
        loadInto(self, \.detail, force: true, client: client) { _ in nextDetail }
        loadInto(self, \.files, force: true, client: client) { _ in nextFiles }
        if diffCommit.head != before, nextFiles == files.value {
            // Azure's list can be the same for a new commit while its patches differ.
            fileDiffs = [:]
            diffGeneration += 1
            for path in openFiles ?? [] { loadDiff(path) }
        }
        loadStack(force: true)
        loadViewed()
    }

    func start(recordView: Bool) {
        loadDetail()
        loadStack()
        loadFiles()
        loadViewed()
        bar.lookUpWorkspace()
        // The detail appears again on every switch back to the page, which isn't a new view.
        guard recordView, !viewRecorded else { return }
        viewRecorded = true
        let summary = summary
        // A write, so it isn't in `readTasks`: opening another PR doesn't undo the view.
        Task { [client] in
            do {
                try await client.recordPrViewed(summary)
            } catch {
                recordViewError = "Couldn't record this view in Activity: \(error.localizedDescription)"
            }
        }
    }

    // MARK: Diffs

    struct JumpRequest: Equatable {
        var path: String
        var nonce: Int
    }

    /// The file the list last asked the diffs to scroll to.
    private(set) var jumpRequest: JumpRequest?
    /// The nonce of the jump the diffs last scrolled to.
    var landedJump: Int?
    /// The file the list last picked, highlighted there.
    private(set) var selectedFile: String?
    /// Files whose diff is open. Nil until both the files and the viewed set
    /// are in; then the first few files not yet viewed start open.
    private var openFiles: Set<String>?

    func isOpen(_ path: String) -> Bool { openFiles?.contains(path) ?? false }

    /// Side by side rather than one column, kept across PRs and launches as on the web.
    var splitDiff = UserDefaults.standard.bool(forKey: "prs.splitDiff") {
        didSet { UserDefaults.standard.set(splitDiff, forKey: "prs.splitDiff") }
    }
    /// Files showing their whole text instead of only the changes.
    var wholeFiles: Set<String> = []

    /// The find bar, shown in one file's diff at a time.
    var find = ReviewFindState()
    private(set) var findPath: String?

    /// Opens the find bar in `path`, or else the file last picked or the first open one.
    func openFind(_ path: String? = nil) {
        let selected = selectedFile.flatMap { isOpen($0) ? $0 : nil }
        guard let target = path ?? selected ?? fileOrder.first(where: isOpen) else { return }
        findPath = target
        find.shown = true
        find.focusRequest += 1
    }

    /// `fallback` stands in for a viewed set that couldn't be read.
    private func seedOpenFiles(fallback: Set<String>? = nil) {
        guard openFiles == nil, let viewed = viewed ?? fallback ?? (viewedError != nil ? [] : nil),
              files.value != nil else { return }
        let unviewed = fileOrder.filter { !viewed.contains($0) }
        openFiles = Set(unviewed.prefix(prFilesOpenAtStart))
        for path in openFiles ?? [] { loadDiff(path) }
    }

    func setOpen(_ path: String, _ open: Bool) {
        var set = openFiles ?? []
        if open { set.insert(path) } else { set.remove(path) }
        openFiles = set
        if open { loadDiff(path) }
    }

    /// J and K: the file `delta` places from the one last picked, in the list's order.
    func stepFile(by delta: Int) {
        if let path = stepSelection(fileOrder, from: selectedFile, by: delta) { jump(to: path) }
    }

    /// N: the next file not yet viewed.
    func jumpToNextUnviewed() {
        guard let viewed else { return }
        if let path = nextUnviewedFile(fileOrder, viewed: viewed, after: selectedFile) { jump(to: path) }
    }

    /// V: marks the file last picked viewed, or unviewed. Not while a comment
    /// is being written in it, since that folds the file and loses the text.
    func toggleSelectedViewed() {
        guard let path = selectedFile, filesByPath[path] != nil, !isWritingComment(in: path) else { return }
        toggleViewed(path)
    }

    /// Opens the file's diff and scrolls to it.
    func jump(to path: String) {
        selectedFile = path
        setOpen(path, true)
        jumpRequest = JumpRequest(path: path, nonce: (jumpRequest?.nonce ?? 0) + 1)
    }

    /// The file with its patch: GitHub's from the list, Azure's once read.
    func diff(_ path: String) -> (file: PrFile?, loading: Bool, error: String?) {
        guard let listed = filesByPath[path] else { return (nil, false, nil) }
        guard case .azure = ref else { return (listed, false, nil) }
        let loaded = fileDiffs[path]
        return (loaded?.value ?? listed, loaded?.loading ?? true, loaded?.error)
    }

    func loadDiff(_ path: String) {
        guard case .azure = ref, let file = filesByPath[path], fileDiffs[path] == nil else { return }
        var pending = Loaded<PrFile>()
        pending.loading = true
        fileDiffs[path] = pending
        let ref = ref
        let generation = diffGeneration
        let client = client
        startRead("diff:\(path)") { [self] in
            var next = Loaded<PrFile>()
            do {
                next.value = try await client.prFileDiff(ref, file: file)
            } catch {
                if Task.isCancelled { return }
                next.error = error.localizedDescription
            }
            guard diffGeneration == generation else { return }
            fileDiffs[path] = next
        }
    }

    // MARK: Viewed files

    /// GitHub keeps the viewed set on the PR; Azure has none, so this Mac
    /// keeps it per server, under the same key a review workspace uses.
    func loadViewed() {
        if case .azure = ref {
            let saved = serverDefaults.data(azureViewedKey(ref)).flatMap { try? JSONDecoder().decode([String].self, from: $0) }
            viewed = Set(saved ?? [])
            seedOpenFiles()
            return
        }
        let ref = ref
        startRead("viewed") { [self] in
            do {
                viewed = Set(try await client.viewedFiles(ref))
                viewedError = nil
                seedOpenFiles()
            } catch {
                if Task.isCancelled { return }
                viewedError = error.localizedDescription
                seedOpenFiles(fallback: [])
            }
        }
    }

    /// Marking a file viewed folds its diff; unmarking opens it. A failure
    /// puts the path back and says so, unless it was marked again since.
    func toggleViewed(_ path: String) {
        guard let current = viewed else { return }
        let isViewed = !current.contains(path)
        setOpen(path, !isViewed)
        viewed = applyingViewed(current, paths: [path], viewed: isViewed)
        if case .azure = ref {
            serverDefaults.set(try? JSONEncoder().encode((viewed ?? []).sorted()), azureViewedKey(ref))
            return
        }
        let token = viewedIntents.record([path])
        let ref = ref
        Task { [client] in
            let failed = await markManyViewed(client, ref, paths: [path], viewed: isViewed)
            guard !failed.isEmpty, let now = viewed else { return }
            viewed = viewedIntents.rollingBack(now, failed: failed, viewed: isViewed, token: token)
            viewedError = viewedFailureMessage(failed, viewed: isViewed)
        }
    }
}
