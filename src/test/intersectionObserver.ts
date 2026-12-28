/**
 * happy-dom has no IntersectionObserver, so this one lets a test say when the
 * observed element is in view. Call `restore` when the test ends.
 */
export function fakeIntersectionObserver() {
  const actual = globalThis.IntersectionObserver;
  let notify: (isIntersecting: boolean) => void = () => {};
  class FakeObserver {
    constructor(callback: IntersectionObserverCallback) {
      notify = (isIntersecting) =>
        callback(
          [{ isIntersecting } as IntersectionObserverEntry],
          this as unknown as IntersectionObserver,
        );
    }
    observe() {}
    disconnect() {}
  }
  globalThis.IntersectionObserver = FakeObserver as unknown as typeof IntersectionObserver;
  return {
    show: (isIntersecting: boolean) => notify(isIntersecting),
    restore: () => {
      globalThis.IntersectionObserver = actual;
    },
  };
}
