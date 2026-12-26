import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
  build: { assetsInlineLimit: 0, license: { fileName: "licenses.md" } },
  // `npm run dev` talks to a server on this machine
  server: { proxy: { "/api": "http://localhost:8899" } },
});
