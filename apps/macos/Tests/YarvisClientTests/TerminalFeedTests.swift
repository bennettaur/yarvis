import Foundation
import Testing
@testable import YarvisClient

@Suite struct TerminalFeedSliceTests {
    @Test func nothingToFeedIsNoSlices() {
        #expect(terminalFeedSlices(count: 0, size: 4).isEmpty)
    }

    @Test func aSmallFrameIsOneSlice() {
        #expect(terminalFeedSlices(count: 3, size: 4) == [0..<3])
        #expect(terminalFeedSlices(count: 4, size: 4) == [0..<4])
    }

    @Test func aLargeFrameIsCutIntoContiguousSlices() {
        #expect(terminalFeedSlices(count: 9, size: 4) == [0..<4, 4..<8, 8..<9])
    }

    @Test func aFullCatchUpFrameIsFedWholeAndInOrder() {
        let frame = (0..<(1024 * 1024 + 7)).map { UInt8(truncatingIfNeeded: $0 * 31) }
        let slices = terminalFeedSlices(count: frame.count)
        #expect(slices.allSatisfy { !$0.isEmpty && $0.count <= terminalFeedSliceBytes })
        #expect(slices.first?.lowerBound == 0)
        #expect(zip(slices, slices.dropFirst()).allSatisfy { $0.upperBound == $1.lowerBound })
        #expect(slices.flatMap { frame[$0] } == frame)
    }
}
