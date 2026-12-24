import CoreGraphics
import Testing
import YarvisClient

private func tabs(_ rest: String...) -> SplitTabs<String> {
    var tabs = SplitTabs("terminals")
    rest.forEach { tabs.open($0) }
    return tabs
}

/// Each side's tabs, with the one showing in brackets and the side in use starred.
private func shape(_ tabs: SplitTabs<String>) -> [String] {
    tabs.sides.map { side in
        let names = tabs.tabs(on: side).map { $0 == tabs.shown(on: side) ? "[\($0)]" : $0 }
        return (tabs.sides.count > 1 && tabs.focusedSide == side ? "*" : "") + names.joined(separator: " ")
    }
}

@Suite struct SplitTabsTests {
    @Test func splitsAndKeepsWhatWasShowing() {
        var t = tabs("a", "b")
        t.select("terminals")
        t.move("b", to: .second)
        #expect(shape(t) == ["[terminals] a", "*[b]"])
        #expect(t.direction == .vertical)

        var first = tabs("a")
        first.move("a", to: .first, along: .horizontal)
        #expect(shape(first) == ["*[a]", "[terminals]"])
        #expect(first.direction == .horizontal)
    }

    @Test func theShortcutMovesAcrossAndBack() {
        var t = tabs("a", "b")
        t.moveSelectedToOtherSide()
        #expect(shape(t) == ["terminals [a]", "*[b]"])
        t.moveSelectedToOtherSide()
        #expect(shape(t) == ["terminals a [b]"])
        #expect(t.direction == nil)
    }

    @Test func aLoneTabStaysPut() {
        var t = tabs()
        t.moveSelectedToOtherSide()
        #expect(shape(t) == ["[terminals]"])
    }

    @Test func joiningASideKeepsTheDirection() {
        var t = tabs("a", "b")
        t.move("b", to: .second, along: .horizontal)
        t.move("terminals", to: .second, along: .vertical)
        #expect(t.direction == .horizontal)
        #expect(shape(t) == ["[a]", "*[terminals] b"])
    }

    @Test func opensOnTheSideInUse() {
        var t = tabs("a")
        t.moveSelectedToOtherSide()
        t.open("b")
        #expect(shape(t) == ["[terminals]", "*a [b]"])
        t.select("terminals")
        t.open("c")
        #expect(shape(t) == ["*terminals [c]", "a [b]"])
    }

    @Test func closingASidesLastTabFolds() {
        var t = tabs("a", "b")
        t.moveSelectedToOtherSide()
        t.select("terminals")
        t.close("b")
        #expect(shape(t) == ["[terminals] a"])
        #expect(t.direction == nil)
    }

    @Test func closingShowsAnotherTabOfThatSide() {
        var t = tabs("a", "b")
        t.move("a", to: .second)
        t.move("b", to: .second)
        t.select("terminals")
        t.close("b")
        #expect(shape(t) == ["*[terminals]", "[a]"])
    }

    @Test func keepsBothSidesBigEnoughToGrab() {
        var t = tabs("a")
        t.moveSelectedToOtherSide()
        t.setRatio(0.01)
        #expect(t.ratio == 0.2)
    }

    @Test func laysOutTheSides() {
        let size = CGSize(width: 201, height: 101)
        let beside = SplitTabsFrames(size: size, strip: 10, direction: .vertical, ratio: 0.5)
        #expect(beside.bodies[.second] == CGRect(x: 101, y: 10, width: 100, height: 91))
        let stacked = SplitTabsFrames(size: size, strip: 10, direction: .horizontal, ratio: 0.5)
        #expect(stacked.strips[.second] == CGRect(x: 0, y: 51, width: 201, height: 10))
        #expect(stacked.bodies[.first] == CGRect(x: 0, y: 10, width: 201, height: 40))
    }

    @Test func aDropPicksTheHalfUnderIt() {
        let one = SplitTabsFrames(size: CGSize(width: 200, height: 110), strip: 10, direction: nil, ratio: 0.5)
        let corner = CGPoint(x: 190, y: 20)
        #expect(one.landing(at: corner, from: .first, stacked: false)?.side == .second)
        let stacked = one.landing(at: corner, from: .first, stacked: true)
        #expect(stacked?.side == .first)
        #expect(stacked?.direction == .horizontal)
        #expect(stacked?.area == CGRect(x: 0, y: 10, width: 200, height: 50))
        // Letting go on the strip the tab came from does nothing.
        #expect(one.landing(at: CGPoint(x: 190, y: 5), from: .first, stacked: false) == nil)
    }

    @Test func aDropMovesOnlyToTheOtherSide() {
        let two = SplitTabsFrames(size: CGSize(width: 201, height: 110), strip: 10, direction: .vertical, ratio: 0.5)
        #expect(two.landing(at: CGPoint(x: 20, y: 50), from: .first, stacked: false) == nil)
        #expect(two.landing(at: CGPoint(x: 190, y: 5), from: .first, stacked: false)?.side == .second)
    }
}
