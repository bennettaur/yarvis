import SwiftUI
import YarvisClient

/// My PRs' ready-to-merge queue: which of the user's open GitHub PRs could
/// merge now, a button that merges them in order, and what holds up the rest.
struct MergeQueueSection: View {
    let model: PrsModel
    @State private var blockedOpen = false

    private var state: MergeQueueState { model.mergeQueue.state }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let queue = state.queue {
                content(queue)
            } else {
                Text("Ready to merge").font(.callout.weight(.medium))
                if state.loadError == nil {
                    Text("Checking which of your PRs can merge…").foregroundStyle(.secondary)
                }
            }
            if let error = state.loadError {
                HStack(spacing: 8) {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                    Button("Retry", action: model.mergeQueue.load).controlSize(.small)
                }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.secondary.opacity(0.2)))
        .onAppear { model.mergeQueue.loadIfStale() }
        .onChange(of: model.resyncs) { model.mergeQueue.load() }
        .onDisappear { model.mergeQueue.wentOffScreen() }
    }

    @ViewBuilder
    private func content(_ queue: MergeQueue) -> some View {
        let (ready, blocked) = (queue.ready, queue.blocked)
        HStack(spacing: 8) {
            title("Ready to merge", count: ready.count)
            Spacer()
            if !ready.isEmpty { mergeControls(ready.count) }
        }
        if ready.isEmpty {
            Text("None of your open PRs can merge yet.").foregroundStyle(.secondary)
        } else {
            ForEach(ready, id: \.summary.ref.key) { entry in
                HStack(spacing: 10) {
                    entryTitle(entry)
                    Spacer(minLength: 8)
                    if let method = entry.mergeMethod {
                        Text(method.queueLabel).font(.caption).foregroundStyle(.tertiary)
                    }
                }
            }
        }
        if let message = state.message { Text(message).textSelection(.enabled) }
        if let error = state.mergeError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
        if !blocked.isEmpty {
            DisclosureGroup(isExpanded: $blockedOpen) {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(blocked, id: \.summary.ref.key) { entry in
                        VStack(alignment: .leading, spacing: 4) {
                            entryTitle(entry)
                            WrapLayout(spacing: 4) {
                                ForEach(entry.blockers, id: \.self) { Chip(text: $0.label, color: .orange) }
                            }
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, 6)
            } label: {
                title("Not ready", count: blocked.count)
            }
        }
        if queue.truncated {
            Text("You have more open PRs than the queue reads; it judged the 50 newest.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    private func title(_ text: String, count: Int) -> some View {
        HStack(spacing: 5) {
            Text(text).font(.callout.weight(.medium))
            Text("\(count)").font(.caption).foregroundStyle(.tertiary)
        }
    }

    @ViewBuilder
    private func mergeControls(_ count: Int) -> some View {
        if state.confirming {
            // Merge leads, clear of where the button that asked was.
            Button("Merge") {
                model.mergeQueue.mergeAll { model.reloadLists() }
            }
            .buttonStyle(.borderedProminent)
            .tint(.green)
            .controlSize(.small)
            Text(mergeQueueConfirmation(ready: count)).font(.caption).foregroundStyle(.secondary).fixedSize()
            Button("Cancel", action: model.mergeQueue.cancelMerge).controlSize(.small)
        } else {
            Button(mergeQueueButtonLabel(ready: count, merging: state.merging), action: model.mergeQueue.askToMerge)
                .buttonStyle(.borderedProminent)
                .tint(.green)
                .controlSize(.small)
                .disabled(state.merging)
                .help("Merge each ready PR in turn, pinned to the commit shown, stopping at the first that can't merge")
        }
    }

    private func entryTitle(_ entry: MergeQueueEntry) -> some View {
        let pr = entry.summary
        let label = "\(pr.ref.displayRepo)#\(pr.ref.number)"
        return Button {
            model.open(pr)
        } label: {
            (Text(label).foregroundStyle(.secondary) + Text(" \(pr.title)"))
                .lineLimit(1)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("Open \(label)")
    }
}
