import type { Metadata, Viewport } from "next";
import { connection } from "next/server";
import { getTabTitle, getThemeConfig } from "@/lib/accent";
import { deriveTheme, themeVars } from "@/lib/theme";
import "./globals.css";

export const viewport: Viewport = {
  width: "device-width",
  initialScale: 1,
};

function iconHref(): string {
  const t = deriveTheme(getThemeConfig());
  const hex = (v: string) => v.replace("#", "").toLowerCase();
  return `/icon/${hex(t.accentGlow)}-${hex(t.accent)}-${hex(t.accent2)}.svg`;
}

export async function generateMetadata(): Promise<Metadata> {
  const name = getTabTitle();
  return {
    title: { default: name, template: `%s - ${name}` },
    description: "Self-hosted VPS control panel",
    robots: { index: false, follow: false },
    icons: { icon: [{ url: iconHref(), type: "image/svg+xml" }] },
  };
}

export default async function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  await connection();
  const theme = themeVars(deriveTheme(getThemeConfig()));
  return (
    <html lang="en" style={theme as React.CSSProperties}>
      <body>{children}</body>
    </html>
  );
}
