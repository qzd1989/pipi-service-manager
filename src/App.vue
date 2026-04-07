<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import {
  ArrowLeft,
  Delete,
  Edit,
  Plus,
  Setting,
  SwitchButton,
  VideoPlay,
} from "@element-plus/icons-vue";
import { ElMessageBox, ElNotification } from "element-plus";
import pipiLogo from "./assets/pipi-logo.svg";

type ServiceConfig = {
  id: string;
  name: string;
  startCommand: string;
  stopCommand: string;
  checkCommand: string;
  autoStart: boolean;
};

type AppConfig = {
  launchAtLogin: boolean;
  services: ServiceConfig[];
};

type ServiceStatus = {
  serviceId: string;
  state: "running" | "stopped" | "error";
  summary: string;
  commandOutput: string;
  checkedAt: number;
};

type AppSnapshot = {
  config: AppConfig;
  statuses: ServiceStatus[];
  launchAtLoginSupported: boolean;
};

type ServiceForm = {
  id: string;
  name: string;
  startCommand: string;
  stopCommand: string;
  checkCommand: string;
  autoStart: boolean;
};

const loading = ref(true);
const saving = ref(false);
const pendingIds = ref<string[]>([]);
const launchAtLogin = ref(false);
const launchAtLoginSupported = ref(false);
const services = ref<ServiceForm[]>([]);
const statuses = ref<ServiceStatus[]>([]);
const page = ref<"list" | "edit" | "settings">("list");
const editingIndex = ref<number | null>(null);
const form = ref<ServiceForm>(createBlankService());

let pollTimer: number | undefined;

const statusMap = computed(() =>
  Object.fromEntries(
    statuses.value.map((status) => [status.serviceId, status]),
  ),
);

const runningCount = computed(
  () => statuses.value.filter((status) => status.state === "running").length,
);

function notifySuccess(title: string, message: string) {
  ElNotification({
    title,
    message,
    type: "success",
    duration: 2200,
  });
}

function notifyError(message: unknown, title = "操作失败") {
  ElNotification({
    title,
    message: String(message),
    type: "error",
    duration: 3200,
  });
}

function createBlankService(): ServiceForm {
  return {
    id: "",
    name: "",
    startCommand: "",
    stopCommand: "",
    checkCommand: "",
    autoStart: false,
  };
}

function toConfig(service: ServiceForm): ServiceConfig {
  return {
    id: service.id.trim(),
    name: service.name.trim(),
    startCommand: service.startCommand.trim(),
    stopCommand: service.stopCommand.trim(),
    checkCommand: service.checkCommand.trim(),
    autoStart: service.autoStart,
  };
}

function applySnapshot(snapshot: AppSnapshot) {
  launchAtLogin.value = snapshot.config.launchAtLogin;
  launchAtLoginSupported.value = snapshot.launchAtLoginSupported;
  services.value = snapshot.config.services.map((item) => ({ ...item }));
  statuses.value = snapshot.statuses;
}

async function loadSnapshot() {
  loading.value = true;
  try {
    const snapshot = await invoke<AppSnapshot>("get_snapshot");
    applySnapshot(snapshot);
  } catch (error) {
    notifyError(error, "加载失败");
  } finally {
    loading.value = false;
  }
}

async function refreshStatuses() {
  try {
    statuses.value = await invoke<ServiceStatus[]>("refresh_statuses");
  } catch (error) {
    notifyError(error, "状态刷新失败");
  }
}

async function saveAll(options?: {
  stayOnList?: boolean;
  silent?: boolean;
  notificationTitle?: string;
  notificationMessage?: string;
}) {
  saving.value = true;

  try {
    const config: AppConfig = {
      launchAtLogin: launchAtLogin.value,
      services: services.value.map(toConfig),
    };
    const snapshot = await invoke<AppSnapshot>("save_config", { config });
    applySnapshot(snapshot);
    if (options?.stayOnList) {
      page.value = "list";
    }
    if (!options?.silent) {
      notifySuccess(
        options?.notificationTitle || "已保存",
        options?.notificationMessage || "配置已更新。",
      );
    }
  } catch (error) {
    notifyError(error);
  } finally {
    saving.value = false;
  }
}

function openCreatePage() {
  editingIndex.value = null;
  form.value = createBlankService();
  page.value = "edit";
}

function openEditPage(index: number) {
  editingIndex.value = index;
  form.value = { ...services.value[index] };
  page.value = "edit";
}

function openSettingsPage() {
  page.value = "settings";
}

function backToList() {
  page.value = "list";
}

async function submitEdit() {
  const next = [...services.value];
  const serviceName = form.value.name.trim() || "服务";
  const isCreate = editingIndex.value === null;
  if (editingIndex.value === null) {
    next.push({ ...form.value });
  } else {
    next[editingIndex.value] = { ...form.value };
  }
  services.value = next;
  await saveAll({
    stayOnList: true,
    notificationTitle: isCreate ? "已添加" : "已保存",
    notificationMessage: `${serviceName} ${isCreate ? "已添加" : "已保存"}`,
  });
}

async function saveSettings() {
  await saveAll({ stayOnList: false });
}

async function handleLaunchAtLoginChange() {
  await saveSettings();
}

async function removeService(index: number) {
  try {
    await ElMessageBox.confirm("删除后会立即保存配置。", "确认删除", {
      confirmButtonText: "删除",
      cancelButtonText: "取消",
      type: "warning",
    });

    const next = [...services.value];
    const serviceName = next[index]?.name || "服务";
    next.splice(index, 1);
    services.value = next;
    await saveAll({
      stayOnList: true,
      notificationTitle: "已删除",
      notificationMessage: `${serviceName} 已删除`,
    });
  } catch (error) {
    if (error !== "cancel") {
      notifyError(error);
    }
  }
}

function statusFor(serviceId: string): ServiceStatus {
  return (
    statusMap.value[serviceId] ?? {
      serviceId,
      state: "stopped",
      summary: "未检测到运行",
      commandOutput: "",
      checkedAt: 0,
    }
  );
}

function statusType(serviceId: string) {
  const state = statusFor(serviceId).state;
  if (state === "running") return "success";
  if (state === "error") return "danger";
  return "info";
}

function statusText(serviceId: string) {
  const state = statusFor(serviceId).state;
  if (state === "running") return "运行中";
  if (state === "error") return "检测失败";
  return "未运行";
}

function canStart(serviceId: string) {
  return statusFor(serviceId).state !== "running";
}

function pending(serviceId: string) {
  return pendingIds.value.includes(serviceId);
}

async function runAction(
  serviceId: string,
  command: "start_service" | "stop_service",
) {
  if (!serviceId) {
    notifyError("请先保存该服务。");
    return;
  }

  pendingIds.value = [...pendingIds.value, serviceId];

  try {
    const status = await invoke<ServiceStatus>(command, { serviceId });
    const serviceName =
      services.value.find((item) => item.id === serviceId)?.name || "服务";
    statuses.value = [
      ...statuses.value.filter((item) => item.serviceId !== serviceId),
      status,
    ];
    notifySuccess(
      command === "start_service" ? "已启动" : "已停止",
      `${serviceName} ${command === "start_service" ? "已启动" : "已停止"}`,
    );
  } catch (error) {
    notifyError(error);
  } finally {
    pendingIds.value = pendingIds.value.filter((item) => item !== serviceId);
  }
}

onMounted(async () => {
  await loadSnapshot();
  pollTimer = window.setInterval(() => {
    void refreshStatuses();
  }, 3000);
});

onBeforeUnmount(() => {
  if (pollTimer) {
    window.clearInterval(pollTimer);
  }
});
</script>

<template>
  <div
    class="min-h-screen bg-[radial-gradient(circle_at_top_left,_rgba(248,216,147,0.42),_transparent_28%),linear-gradient(180deg,_#f8f2e7_0%,_#efe5d5_100%)] text-stone-800"
  >
    <div
      class="mx-auto flex min-h-screen w-full max-w-none flex-col px-[clamp(20px,3vw,56px)] py-[clamp(20px,2.8vw,44px)]"
    >
      <template v-if="page === 'list'">
        <div class="mb-5 grid gap-4 lg:grid-cols-[1.4fr_0.9fr]">
          <div
            class="overflow-hidden rounded-3xl border border-white/60 bg-white/75 px-6 py-5 shadow-[0_18px_60px_rgba(122,88,63,0.12)] backdrop-blur"
          >
            <div class="flex items-center justify-between gap-4">
              <div class="flex items-center gap-4">
                <img
                  :src="pipiLogo"
                  alt="Pipi logo"
                  class="h-16 w-16 rounded-2xl bg-amber-50 p-2"
                />
                <div>
                  <div class="mt-1 text-2xl font-semibold text-stone-900">
                    皮皮服务管理器
                  </div>
                  <div class="mt-1 text-sm text-stone-500">
                    管理后台运行的自定义命令行服务
                  </div>
                </div>
              </div>
              <el-button
                circle
                size="large"
                class="!border-stone-200/70 !bg-white/80 !text-stone-700 shadow-sm backdrop-blur"
                @click="openSettingsPage"
              >
                <el-icon><Setting /></el-icon>
              </el-button>
            </div>
          </div>

          <div class="grid grid-cols-2 gap-4">
            <div
              class="rounded-3xl border border-white/60 bg-white/80 px-5 py-4 shadow-[0_18px_60px_rgba(122,88,63,0.08)]"
            >
              <div class="text-xs uppercase tracking-[0.2em] text-stone-400">
                服务数
              </div>
              <div class="mt-3 text-3xl font-semibold text-stone-900">
                {{ services.length }}
              </div>
            </div>
            <div
              class="rounded-3xl border border-white/60 bg-white/80 px-5 py-4 shadow-[0_18px_60px_rgba(122,88,63,0.08)]"
            >
              <div class="text-xs uppercase tracking-[0.2em] text-stone-400">
                运行中
              </div>
              <div class="mt-3 text-3xl font-semibold text-emerald-700">
                {{ runningCount }}
              </div>
            </div>
          </div>
        </div>

        <div
          class="flex-1 rounded-[28px] border border-white/60 bg-white/78 p-5 shadow-[0_22px_70px_rgba(122,88,63,0.12)] backdrop-blur"
        >
          <div class="mb-4 flex flex-wrap items-center justify-between gap-3">
            <div class="text-sm text-stone-500">服务列表</div>
            <el-button
              type="primary"
              size="large"
              class="!rounded-full !px-5"
              @click="openCreatePage"
            >
              <el-icon class="mr-1"><Plus /></el-icon>
              添加服务
            </el-button>
          </div>

          <el-empty
            v-if="!loading && services.length === 0"
            description="还没有服务"
            class="py-16"
          />

          <el-skeleton v-else-if="loading" :rows="6" animated />

          <el-table
            v-else
            :data="services"
            class="overflow-hidden"
            size="large"
            empty-text="还没有服务"
          >
            <el-table-column label="ID" width="90" align="center">
              <template #default="{ row }">
                <span
                  class="rounded-full bg-stone-100 px-2 py-0.5 font-mono text-[11px] text-stone-500"
                >
                  {{ row.id }}
                </span>
              </template>
            </el-table-column>

            <el-table-column label="名称" min-width="140">
              <template #default="{ row }">
                <div class="font-semibold text-stone-900">
                  {{ row.name || "未命名服务" }}
                </div>
              </template>
            </el-table-column>

            <el-table-column label="状态" min-width="80">
              <template #default="{ row }">
                <div class="flex">
                  <el-tag
                    :type="statusType(row.id)"
                    effect="light"
                    round
                    class="w-fit"
                  >
                    {{ statusText(row.id) }}
                  </el-tag>
                </div>
              </template>
            </el-table-column>

            <el-table-column label="随程序启动" min-width="120" align="center">
              <template #default="{ row }">
                <el-tag
                  :type="row.autoStart ? 'warning' : 'info'"
                  effect="plain"
                  round
                >
                  {{ row.autoStart ? "是" : "否" }}
                </el-tag>
              </template>
            </el-table-column>

            <el-table-column label="操作" min-width="320" align="center">
              <template #default="{ row, $index }">
                <div class="flex justify-end gap-2">
                  <el-button
                    type="success"
                    plain
                    :loading="pending(row.id)"
                    :disabled="!canStart(row.id)"
                    @click="runAction(row.id, 'start_service')"
                  >
                    <el-icon class="mr-1"><VideoPlay /></el-icon>
                    启动
                  </el-button>
                  <el-button
                    type="warning"
                    plain
                    :loading="pending(row.id)"
                    @click="runAction(row.id, 'stop_service')"
                  >
                    <el-icon class="mr-1"><SwitchButton /></el-icon>
                    停止
                  </el-button>
                  <el-button plain @click="openEditPage($index)">
                    <el-icon class="mr-1"><Edit /></el-icon>
                    编辑
                  </el-button>
                  <el-button plain type="danger" @click="removeService($index)">
                    <el-icon class="mr-1"><Delete /></el-icon>
                    删除
                  </el-button>
                </div>
              </template>
            </el-table-column>
          </el-table>
        </div>
      </template>

      <template v-else-if="page === 'edit'">
        <div
          class="w-full rounded-[28px] border border-white/60 bg-white/80 p-6 shadow-[0_22px_70px_rgba(122,88,63,0.12)] backdrop-blur"
        >
          <div class="mb-6 flex items-center justify-between">
            <div>
              <div class="mt-2 text-2xl font-semibold text-stone-900">
                {{ editingIndex === null ? "添加服务" : "编辑服务" }}
              </div>
            </div>

            <el-button text @click="backToList">
              <el-icon class="mr-1"><ArrowLeft /></el-icon>
              返回列表
            </el-button>
          </div>

          <el-form
            label-position="top"
            class="grid grid-cols-1 gap-5 md:grid-cols-2"
          >
            <el-form-item label="服务名称" class="!mb-0 md:col-span-2">
              <el-input
                v-model="form.name"
                size="large"
                placeholder=""
                autocomplete="off"
                autocapitalize="off"
                autocorrect="off"
                spellcheck="false"
              />
            </el-form-item>

            <el-form-item label="启动命令" class="!mb-0 md:col-span-2">
              <el-input
                v-model="form.startCommand"
                type="textarea"
                :rows="3"
                resize="vertical"
                placeholder="输入一段完整的合法 shell 组合"
              />
            </el-form-item>

            <el-form-item label="停止命令" class="!mb-0 md:col-span-2">
              <el-input
                v-model="form.stopCommand"
                type="textarea"
                :rows="3"
                resize="vertical"
                placeholder="输入一段完整的合法 shell 组合"
              />
            </el-form-item>

            <el-form-item label="检测命令" class="!mb-0 md:col-span-2">
              <el-input
                v-model="form.checkCommand"
                type="textarea"
                :rows="3"
                resize="vertical"
                placeholder="输出 1 为正常，输出非 1 为不正常"
              />
            </el-form-item>

            <div
              class="rounded-3xl border border-stone-200/70 bg-stone-50/80 px-4 py-4 md:col-span-2"
            >
              <div class="flex items-center justify-between gap-4">
                <div>
                  <div class="font-semibold text-stone-900">是否随程序启动</div>
                </div>
                <el-switch v-model="form.autoStart" size="large" />
              </div>
            </div>

            <div class="flex justify-end gap-3 md:col-span-2">
              <el-button size="large" @click="backToList">取消</el-button>
              <el-button
                type="primary"
                size="large"
                :loading="saving"
                @click="submitEdit"
              >
                保存服务
              </el-button>
            </div>
          </el-form>
        </div>
      </template>

      <template v-else>
        <div
          class="w-full rounded-[28px] border border-white/60 bg-white/82 p-6 shadow-[0_22px_70px_rgba(122,88,63,0.12)] backdrop-blur"
        >
          <div class="mb-6 flex items-center justify-between">
            <div>
              <div class="mt-2 text-2xl font-semibold text-stone-900">配置</div>
            </div>

            <el-button text @click="backToList">
              <el-icon class="mr-1"><ArrowLeft /></el-icon>
              返回
            </el-button>
          </div>

          <el-form label-position="top">
            <div
              class="rounded-3xl border border-stone-200/70 bg-stone-50/80 px-4 py-4"
            >
              <div class="flex items-center justify-between gap-4">
                <div>
                  <div class="font-semibold text-stone-900">是否开机启动</div>
                </div>
                <el-switch
                  v-model="launchAtLogin"
                  size="large"
                  :disabled="!launchAtLoginSupported"
                  @change="handleLaunchAtLoginChange"
                />
              </div>
            </div>
          </el-form>
        </div>
      </template>
    </div>
  </div>
</template>
