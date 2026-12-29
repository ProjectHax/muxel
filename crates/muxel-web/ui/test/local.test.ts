import { expect, test } from "vitest";
import { addressOf, isLocal } from "../src/local";

test("only addresses of the computer itself are local", () => {
  for (const url of [
    "http://localhost:3000/a?b",
    "http://shop.localhost:8080",
    "http://127.0.0.1:5173/",
    "http://127.1.2.3/",
    "http://0.0.0.0:4000",
    "http://[::1]:3000/",
    "https://localhost/",
  ]) {
    expect(isLocal(url), url).toBe(true);
  }
  for (const url of [
    "https://example.com/",
    "http://localhost.example.com/",
    "http://192.168.1.2:3000/",
    "file:///localhost",
    "javascript:alert(1)",
    "localhost:3000",
    "",
  ]) {
    expect(isLocal(url), url).toBe(false);
  }
});

test("an address can be typed short", () => {
  expect(addressOf(":3000")).toBe("http://localhost:3000");
  expect(addressOf("3000/docs")).toBe("http://localhost:3000/docs");
  expect(addressOf(" localhost:5173/a ")).toBe("http://localhost:5173/a");
  expect(addressOf("example.com")).toBe("https://example.com/");
  expect(addressOf("http://127.0.0.1:80/x")).toBe("http://127.0.0.1/x");
  expect(addressOf("javascript:alert(1)")).toBe(null);
  expect(addressOf("ftp://example.com")).toBe(null);
  expect(addressOf("  ")).toBe(null);
});
