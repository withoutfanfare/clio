import { createRouter, createWebHashHistory } from "vue-router";

const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    {
      path: "/",
      name: "home",
      component: () => import("@/views/HomeView.vue"),
    },
    {
      path: "/memory/:id",
      name: "memory-detail",
      component: () => import("@/views/HomeView.vue"),
    },
    {
      path: "/work",
      name: "work",
      component: () => import("@/views/WorkView.vue"),
    },
    {
      path: "/attention",
      name: "attention",
      component: () => import("@/views/AttentionView.vue"),
    },
    {
      path: "/inbox",
      name: "inbox",
      component: () => import("@/views/InboxView.vue"),
    },
    {
      path: "/memory-health",
      name: "memory-health",
      component: () => import("@/views/MemoryHealthView.vue"),
    },
    {
      path: "/stats",
      name: "stats",
      component: () => import("@/views/StatsView.vue"),
    },
    {
      path: "/namespaces",
      name: "namespaces",
      component: () => import("@/views/NamespacesView.vue"),
    },
    {
      path: "/tools",
      name: "tools",
      component: () => import("@/views/ToolsView.vue"),
    },
    {
      path: "/context-builder",
      name: "context-builder",
      component: () => import("@/views/ContextBuilderView.vue"),
    },
    {
      path: "/settings",
      name: "settings",
      component: () => import("@/views/SettingsView.vue"),
    },
  ],
});

export default router;
