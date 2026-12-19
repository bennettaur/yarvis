import Foundation
import Testing
@testable import YarvisClient

/// Toronto, which changes clocks: 2026-03-08 is 23 hours long and 2026-11-01 is 25.
private let toronto: CalendarGrid = {
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "America/Toronto")!
    return CalendarGrid(calendar: cal)
}()

private func local(_ y: Int, _ m: Int, _ d: Int, _ h: Int = 0, _ min: Int = 0) -> Date {
    toronto.calendar.date(from: DateComponents(year: y, month: m, day: d, hour: h, minute: min))!
}

private func timed(_ id: String, _ start: String, _ end: String) -> CalendarEvent {
    CalendarEvent(id: id, title: id, start: start, end: end)
}

@Suite struct CalendarGridTests {
    @Test func readsOffsetsZuluFractionsAndBareDates() {
        #expect(parseEventTime("2026-11-24T09:00:00-05:00") == local(2026, 11, 24, 9))
        #expect(parseEventTime("2026-11-24T14:00:00Z") == local(2026, 11, 24, 9))
        #expect(parseEventTime("2026-11-24T14:00:00.500Z") == local(2026, 11, 24, 9).addingTimeInterval(0.5))
        #expect(parseEventTime("2026-11-24") == Date(timeIntervalSince1970: 1_795_478_400))
        #expect(parseEventTime("") == nil)
        #expect(parseEventTime("soon") == nil)
    }

    @Test func weeksStartOnSundayWhateverTheLocale() {
        var cal = toronto.calendar
        cal.firstWeekday = 2
        let grid = CalendarGrid(calendar: cal)
        // Tuesday.
        let days = grid.weekDays(local(2026, 11, 24, 15))
        #expect(days.first == local(2026, 11, 22))
        #expect(days.last == local(2026, 11, 28))
        #expect(grid.weekRange(local(2026, 11, 22)) == local(2026, 11, 22)..<local(2026, 11, 29))
    }

    @Test func theMonthGridIsSixWholeWeeks() {
        let days = toronto.monthGridDays(local(2026, 11, 24))
        #expect(days.count == 42)
        // November 2026 starts on a Sunday.
        #expect(days.first == local(2026, 11, 1))
        #expect(days.last == local(2026, 12, 12))
        let feb = toronto.monthGridDays(local(2026, 2, 10))
        #expect(feb.first == local(2026, 2, 1))
        let march = toronto.monthRange(local(2026, 3, 31))
        #expect(march.lowerBound == local(2026, 3, 1))
        #expect(march.upperBound == local(2026, 4, 12))
        #expect(toronto.addMonths(local(2026, 1, 31), 1) == local(2026, 2, 1))
        #expect(toronto.addMonths(local(2026, 1, 15), -1) == local(2025, 12, 1))
    }

    @Test func daysFollowClockChanges() {
        let spring = toronto.dayRange(local(2026, 3, 8, 12))
        #expect(spring.upperBound.timeIntervalSince(spring.lowerBound) == 23 * 3600)
        let fall = toronto.dayRange(local(2026, 11, 1, 12))
        #expect(fall.upperBound.timeIntervalSince(fall.lowerBound) == 25 * 3600)
        // Every cell of a month with a clock change is still a midnight.
        for day in toronto.monthGridDays(local(2026, 3, 1)) {
            #expect(toronto.minutesIntoDay(day) == 0)
        }
        #expect(toronto.dayKey(local(2026, 3, 8, 23, 30)) == "2026-03-08")
    }

    @Test func splitsAllDayAndTimedEventsForADay() {
        let day = local(2026, 11, 24)
        let events = [
            timed("late", "2026-11-24T15:00:00-05:00", "2026-11-24T16:00:00-05:00"),
            timed("early", "2026-11-24T09:00:00-05:00", "2026-11-24T10:00:00-05:00"),
            timed("overnight", "2026-11-23T23:00:00-05:00", "2026-11-24T01:00:00-05:00"),
            timed("endsAtMidnight", "2026-11-23T22:00:00-05:00", "2026-11-24T00:00:00-05:00"),
            timed("tomorrow", "2026-11-25T00:00:00-05:00", "2026-11-25T01:00:00-05:00"),
            timed("instant", "2026-11-24T00:00:00-05:00", "2026-11-24T00:00:00-05:00"),
            CalendarEvent(id: "trip", title: "trip", start: "2026-11-23", end: "2026-11-25", allDay: true),
            CalendarEvent(id: "yesterday", title: "y", start: "2026-11-23", end: "2026-11-24", allDay: true),
        ]
        let split = toronto.eventsForDay(events, day: day)
        #expect(split.allDay.map(\.id) == ["trip"])
        #expect(split.timed.map(\.id) == ["overnight", "instant", "early", "late"])
    }

    @Test func allDayDatesAreNotShiftedByTheTimeZone() {
        var tokyo = Calendar(identifier: .gregorian)
        tokyo.timeZone = TimeZone(identifier: "Asia/Tokyo")!
        let grid = CalendarGrid(calendar: tokyo)
        let holiday = CalendarEvent(id: "h", title: "h", start: "2026-11-24", end: "2026-11-25", allDay: true)
        let day = tokyo.date(from: DateComponents(year: 2026, month: 11, day: 24))!
        #expect(grid.eventsForDay([holiday], day: day).allDay.count == 1)
        #expect(grid.startDay(holiday) == day)
    }

    @Test func groupsTheAgendaByStartDay() {
        let events = [
            timed("b", "2026-11-25T09:00:00-05:00", "2026-11-25T10:00:00-05:00"),
            timed("a", "2026-11-24T23:30:00-05:00", "2026-11-25T00:30:00-05:00"),
            CalendarEvent(id: "c", title: "c", start: "2026-11-25", end: "2026-11-26", allDay: true),
            timed("broken", "", ""),
        ]
        let groups = toronto.groupByDay(events)
        #expect(groups.map(\.day) == [local(2026, 11, 24), local(2026, 11, 25)])
        #expect(groups.map { $0.events.map(\.id) } == [["a"], ["b", "c"]])
    }

    @Test func placesEventsOnTheDayAndClampsToIt() {
        let day = local(2026, 11, 24)
        let p = toronto.placement(timed("x", "2026-11-24T09:30:00-05:00", "2026-11-24T11:00:00-05:00"), day: day)
        #expect(p.startMinute == 570 && p.minutes == 90)
        let overnight = toronto.placement(timed("o", "2026-11-23T23:00:00-05:00", "2026-11-24T01:00:00-05:00"), day: day)
        #expect(overnight.startMinute == 0 && overnight.minutes == 60)
        let tiny = toronto.placement(timed("t", "2026-11-24T12:00:00-05:00", "2026-11-24T12:05:00-05:00"), day: day)
        #expect(tiny.minutes == 15)
        let noEnd = toronto.placement(timed("n", "2026-11-24T12:00:00-05:00", ""), day: day)
        #expect(noEnd.minutes == 30)
        let late = toronto.placement(timed("l", "2026-11-24T23:00:00-05:00", "2026-11-25T02:00:00-05:00"), day: day)
        #expect(late.startMinute == 1380 && late.minutes == 60)
        // The 25-hour day still fills the 24 hour lines, and its events sit
        // at their wall-clock times.
        let fallDay = local(2026, 11, 1)
        let all = toronto.placement(timed("f", "2026-11-01T00:00:00-04:00", "2026-11-02T00:00:00-05:00"), day: fallDay)
        #expect(all.startMinute == 0 && all.minutes == 1440)
        let fallNoon = toronto.placement(timed("n", "2026-11-01T12:00:00-05:00", "2026-11-01T13:00:00-05:00"), day: fallDay)
        #expect(fallNoon.startMinute == 720 && fallNoon.minutes == 60)
    }

    @Test func theSpringForwardDayKeepsWallClockTimes() {
        let day = local(2026, 3, 8)
        let range = toronto.dayRange(day)
        #expect(range.upperBound.timeIntervalSince(range.lowerBound) == 23 * 3600)
        // 1:00 EST to 4:00 EDT is two real hours across the skipped hour.
        let across = toronto.placement(timed("a", "2026-03-08T01:00:00-05:00", "2026-03-08T04:00:00-04:00"), day: day)
        #expect(across.startMinute == 60 && across.minutes == 180)
        let evening = toronto.placement(timed("e", "2026-03-08T18:00:00-04:00", "2026-03-08T19:30:00-04:00"), day: day)
        #expect(evening.startMinute == 1080 && evening.minutes == 90)
        let split = toronto.eventsForDay([timed("e", "2026-03-08T18:00:00-04:00", "2026-03-08T19:30:00-04:00"),
                                          timed("next", "2026-03-09T00:00:00-04:00", "2026-03-09T01:00:00-04:00")],
                                         day: day)
        #expect(split.timed.map(\.id) == ["e"])
    }

    @Test func anAllDayEventWithNoEndCoversOnlyItsStart() {
        let event = CalendarEvent(id: "a", title: "a", start: "2026-11-24", end: "", allDay: true)
        #expect(CalendarGrid.allDay(event, covers: "2026-11-24"))
        #expect(!CalendarGrid.allDay(event, covers: "2026-11-25"))
        #expect(!CalendarGrid.allDay(event, covers: "2026-11-23"))
    }

    @Test func overlappingEventsShareColumns() {
        let laid = assignLanes([
            timed("a", "2026-11-24T09:00:00Z", "2026-11-24T10:00:00Z"),
            timed("b", "2026-11-24T09:30:00Z", "2026-11-24T10:30:00Z"),
            timed("c", "2026-11-24T10:00:00Z", "2026-11-24T11:00:00Z"),
            timed("d", "2026-11-24T11:00:00Z", "2026-11-24T12:00:00Z"),
        ])
        let lanes = Dictionary(uniqueKeysWithValues: laid.map { ($0.id, [$0.lane, $0.lanes]) })
        // a, b and c chain into one cluster; c reuses a's column once a ends.
        #expect(lanes["a"] == [0, 2])
        #expect(lanes["b"] == [1, 2])
        #expect(lanes["c"] == [0, 2])
        // d starts as the cluster ends, so it gets the full width.
        #expect(lanes["d"] == [0, 1])
        #expect(assignLanes([]).isEmpty)
    }

    @Test func threeAtOnceGetThreeColumns() {
        let laid = assignLanes([
            timed("a", "2026-11-24T09:00:00Z", "2026-11-24T12:00:00Z"),
            timed("b", "2026-11-24T09:00:00Z", "2026-11-24T10:00:00Z"),
            timed("c", "2026-11-24T09:15:00Z", "2026-11-24T09:45:00Z"),
            timed("d", "2026-11-24T10:00:00Z", "2026-11-24T11:00:00Z"),
        ])
        #expect(laid.map(\.lane) == [0, 1, 2, 1])
        #expect(Set(laid.map(\.lanes)) == [3])
    }

    @Test func hourLabels() {
        #expect(hourLabel(1) == "1 AM")
        #expect(hourLabel(9) == "9 AM")
        #expect(hourLabel(12) == "12 PM")
        #expect(hourLabel(13) == "1 PM")
        #expect(hourLabel(23) == "11 PM")
    }
}

private func client(_ status: Int = 200, _ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (status, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

@Suite struct CalendarAPITests {
    @Test func readsStatusAndEvents() async throws {
        let (c, _) = client(200, #"{"configured":true,"connected":false,"scope":null,"canCreateEvents":false}"#)
        #expect(try await c.calendarStatus() == CalendarStatus(configured: true, connected: false))

        let (e, id) = client(200, """
        [{"id":"1","title":"Standup","start":"2026-11-24T09:00:00-05:00","end":"2026-11-24T09:15:00-05:00",
          "allDay":false,"location":null,"meetLink":"https://meet.google.com/x","htmlLink":null,
          "response":"accepted","optional":false,"attachments":[]}]
        """)
        let events = try await e.upcomingCalendarEvents()
        #expect(events.first?.meetLink == "https://meet.google.com/x")
        #expect(events.first?.location == nil)

        let (placed, _) = client(200, """
        [{"id":"2","title":"Lunch","start":"2026-11-24T12:00:00-05:00","end":"2026-11-24T13:00:00-05:00",
          "allDay":false,"location":"Café","meetLink":null,"htmlLink":"https://calendar.google.com/e/2"}]
        """)
        let lunch = try #require(try await placed.upcomingCalendarEvents().first)
        #expect(lunch.location == "Café")
        #expect(lunch.htmlLink == "https://calendar.google.com/e/2")
        #expect(events.first?.startDate == local(2026, 11, 24, 9))
        let (req, _) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/calendar/events")
    }

    @Test func asksForARangeInUTC() async throws {
        let (c, id) = client(200, "[]")
        _ = try await c.calendarEvents(from: local(2026, 11, 22), to: local(2026, 11, 29))
        let (req, _) = try #require(StubProtocol.recorded(id).first)
        let items = URLComponents(url: req.url!, resolvingAgainstBaseURL: false)?.queryItems ?? []
        let query = Dictionary(uniqueKeysWithValues: items.map { ($0.name, $0.value ?? "") })
        #expect(query["timeMin"] == "2026-11-22T05:00:00.000Z")
        #expect(query["timeMax"] == "2026-11-29T05:00:00.000Z")
        #expect(query["max"] == "250")
    }

    @Test func disconnectPostsAndAuthURLIsRead() async throws {
        let (c, id) = client(200, #"{"url":"https://accounts.google.com/o/oauth2"}"#)
        #expect(try await c.calendarAuthURL() == "https://accounts.google.com/o/oauth2")
        try await c.disconnectCalendar()
        let reqs = StubProtocol.recorded(id)
        #expect(reqs.last?.0.httpMethod == "POST")
        #expect(reqs.last?.0.url?.path == "/api/sidecar/api/calendar/disconnect")
    }
}

@Suite struct CalendarBucketTests {
    @Test func bucketsEveryDayOfTheRangeWithColumns() {
        let range = toronto.weekRange(local(2026, 11, 24))
        let buckets = toronto.buckets([
            timed("a", "2026-11-24T09:00:00-05:00", "2026-11-24T10:00:00-05:00"),
            timed("b", "2026-11-24T09:30:00-05:00", "2026-11-24T10:30:00-05:00"),
            CalendarEvent(id: "trip", title: "trip", start: "2026-11-25", end: "2026-11-27", allDay: true),
        ], in: range)
        #expect(buckets.count == 7)
        #expect(buckets["2026-11-24"]?.laid.map(\.lanes) == [2, 2])
        #expect(buckets["2026-11-25"]?.allDay.map(\.id) == ["trip"])
        #expect(buckets["2026-11-26"]?.all.map(\.id) == ["trip"])
        #expect(buckets["2026-11-27"]?.all.isEmpty == true)
    }

    /// "+N more" opens the day view, which loads only that day's range. That
    /// range has to show every event the month cell counted, the hidden ones
    /// included, for a day outside the month and across a clock change.
    @Test func moreOpensADayRangeHoldingEveryEventTheCellCounted() {
        let month = toronto.monthRange(local(2026, 11, 10))
        let events = [
            // Starts the evening before and runs past midnight.
            timed("late", "2026-11-30T23:00:00-05:00", "2026-12-01T01:00:00-05:00"),
            CalendarEvent(id: "trip", title: "trip", start: "2026-11-30", end: "2026-12-02", allDay: true),
            timed("a", "2026-12-01T09:00:00-05:00", "2026-12-01T10:00:00-05:00"),
            timed("b", "2026-12-01T11:00:00-05:00", "2026-12-01T12:00:00-05:00"),
            timed("c", "2026-12-01T13:00:00-05:00", "2026-12-01T14:00:00-05:00"),
            timed("d", "2026-12-01T23:30:00-05:00", "2026-12-01T23:45:00-05:00"),
            timed("next", "2026-12-02T00:00:00-05:00", "2026-12-02T01:00:00-05:00"),
        ]
        // December 1 is a trailing cell of November's grid.
        let day = local(2026, 12, 1)
        #expect(month.contains(day))
        let cell = toronto.buckets(events, in: month)[toronto.dayKey(day)]?.all ?? []
        let split = CalendarGrid.monthCell(cell, limit: 4)
        #expect(split.shown.count == 4)
        #expect(split.more == 2)

        let range = toronto.dayRange(day)
        #expect(range == day..<local(2026, 12, 2))
        let opened = toronto.buckets(events, in: range)[toronto.dayKey(day)]?.all ?? []
        #expect(opened.map(\.id) == cell.map(\.id))
        #expect(!opened.contains { $0.id == "next" })

        // November 1 is 25 hours long, and its last hour still belongs to it.
        let fallBack = toronto.dayRange(local(2026, 11, 1))
        #expect(fallBack.upperBound.timeIntervalSince(fallBack.lowerBound) == 25 * 3600)
        let lateEvent = timed("late", "2026-11-01T23:30:00-05:00", "2026-11-01T23:50:00-05:00")
        #expect(toronto.buckets([lateEvent], in: fallBack)["2026-11-01"]?.all.map(\.id) == ["late"])
    }

    /// The popover's time line. ICU may put a narrow space before AM, so
    /// the checks ignore which space it is.
    @Test func theDetailTimeNamesTheDayAndBothEnds() {
        let us = Locale(identifier: "en_US")
        func text(_ event: CalendarEvent) -> String {
            toronto.detailTime(event, locale: us).replacingOccurrences(of: "\u{202F}", with: " ")
        }
        #expect(text(timed("a", "2026-11-24T09:00:00-05:00", "2026-11-24T10:30:00-05:00"))
            == "Tuesday, November 24 · 9:00 AM – 10:30 AM")
        // Past midnight, the end says which day.
        let late = text(timed("b", "2026-11-24T23:00:00-05:00", "2026-11-25T01:00:00-05:00"))
        #expect(late.hasPrefix("Tuesday, November 24 · 11:00 PM – "))
        #expect(late.contains("Wed"))
        // An all-day date is a local date, not an instant shifted by the time zone.
        #expect(text(CalendarEvent(id: "c", title: "c", start: "2026-11-25", end: "2026-11-26", allDay: true))
            == "All day · Wednesday, November 25")
        #expect(text(timed("d", "soon", "")) == "soon")
    }

    @Test func aCellWithinItsLimitHasNoMore() {
        let one = [timed("a", "2026-12-01T09:00:00-05:00", "2026-12-01T10:00:00-05:00")]
        #expect(CalendarGrid.monthCell(one, limit: 4).more == 0)
        #expect(CalendarGrid.monthCell([], limit: 4).shown.isEmpty)
    }
}
