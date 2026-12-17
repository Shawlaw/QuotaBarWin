import type { ResolvedLanguage } from "./catalog";

/**
 * Copy introduced by the source-aware Add Provider page. Kept separate from the
 * main catalog so source management and the add page can evolve independently.
 */
export type ProviderCatalogCopy = {
  searchPlaceholder: string;
  allSources: string;
  sourceFilterLabel: string;
  noMatchingProviders: string;
  clearFilters: string;
  sourceStatusOk: string;
  sourceStatusCache: string;
  sourceStatusStale: string;
  sourceStatusError: string;
  sourceStatusDisabled: string;
  sourceUrlEmpty: string;
  sourceDisabledHint: string;
  noSources: string;
  refreshSource: string;
  refreshingSource: string;
  refreshSourceFailed: string;
  collapseSource: (name: string) => string;
  expandSource: (name: string) => string;
  sourceProvidersCount: (count: number) => string;
  showSharedProviders: (count: number) => string;
  allInstalled: string;
  updateProvider: (count: number) => string;
  applyUpdatesConfirmTitle: string;
  applyUpdatesConfirmBody: (count: number) => string;
  confirmApplyUpdates: (count: number) => string;
  updateCheckFailedFor: (name: string, message: string) => string;
  updateCheckFailedGeneric: string;
  restoreSource: string;
  relinkSource: string;
  sourceMissing: string;
  sourceDisabled: string;
  sourceUnavailable: string;
  sourceAddressChanged: string;
  sourceUnconfirmed: string;
  installedSourceRemovedHint: string;
  installedSourceDisabledHint: string;
  installedSourceUnavailableHint: string;
  installedSourceChangedHint: string;
  installedUnconfirmedHint: string;
  sourceListingDelisted: string;
  sourceListingAddressChanged: string;
  sourceListingAmbiguous: string;
  installedDelistedHint: string;
  installedAddressChangedHint: string;
  installedAmbiguousHint: string;
  restoredSourceMessage: (sourceName: string) => string;
  relinkDialogTitle: string;
  relinkDialogDescription: (count: number) => string;
  relinkTargetLabel: string;
  relinkNoTargets: string;
  relinkCurrentSource: string;
  relinkNewSource: string;
  relinkSourceAddress: string;
  relinkManifestAddress: string;
  relinkNoAddress: string;
  relinkVersion: string;
  relinkPermissions: string;
  relinkNoPermissions: string;
  relinkPermissionsUnionNote: string;
  relinkPermissionsMissing: string;
  relinkCredentialWarning: string;
  relinkAffectedAccounts: string;
  relinkConfirm: string;
  relinkMigrating: string;
  relinkResult: (migrated: number, skipped: number, failed: number) => string;
  relinkFailed: (name: string, error: string) => string;
  accountCountShort: (count: number) => string;
  versionLabel: string;
  sourceLabel: string;
};

const en: ProviderCatalogCopy = {
  searchPlaceholder: "Search providers",
  allSources: "All sources",
  sourceFilterLabel: "Source",
  noMatchingProviders: "No providers match the current filters",
  clearFilters: "Clear filters",
  sourceStatusOk: "Loaded",
  sourceStatusCache: "Cached",
  sourceStatusStale: "Cached · refresh failed",
  sourceStatusError: "Failed to load",
  sourceStatusDisabled: "Disabled",
  sourceUrlEmpty: "Source URL is empty",
  sourceDisabledHint: "Enable this source to list its providers.",
  noSources:
    "No sources are configured. Add a source, or install a Provider from a manifest URL below.",
  refreshSource: "Refresh source",
  refreshingSource: "Refreshing...",
  refreshSourceFailed: "Failed to refresh this source",
  collapseSource: (name) => `Collapse ${name}`,
  expandSource: (name) => `Expand ${name}`,
  sourceProvidersCount: (count) => `${count} provider${count === 1 ? "" : "s"}`,
  allInstalled: "All installed",
  showSharedProviders: (count) => `Show ${count} shared provider${count === 1 ? "" : "s"} from this source`,
  updateProvider: (count) =>
    count > 1 ? `Update provider (${count})` : "Update provider",
  applyUpdatesConfirmTitle: "Apply provider updates",
  applyUpdatesConfirmBody: (count) =>
    `Apply updates for ${count} account${count === 1 ? "" : "s"} in this group? Account settings stay unchanged.`,
  confirmApplyUpdates: (count) => `Apply ${count} update${count === 1 ? "" : "s"}`,
  updateCheckFailedFor: (name, message) => `${name}: update check failed. ${message}`,
  updateCheckFailedGeneric: "Update check failed",
  restoreSource: "Restore source",
  relinkSource: "Re-link source",
  sourceMissing: "Source removed",
  sourceDisabled: "Source disabled",
  sourceUnavailable: "Source temporarily unavailable",
  sourceAddressChanged: "Source address changed",
  sourceUnconfirmed: "Legacy source unconfirmed",
  installedSourceRemovedHint:
    "The source for this group was removed. Accounts can still be updated manually; restore the source or re-link them to another source.",
  installedSourceDisabledHint:
    "The source for this group is disabled. Restore it or re-link the accounts to another source.",
  installedSourceUnavailableHint:
    "The source for this group is temporarily unavailable. Accounts can still be updated manually; retry the source or re-link them to another source.",
  installedSourceChangedHint:
    "The configured source address no longer matches this group. Accounts keep their saved manifest until you re-link them to a verified source.",
  installedUnconfirmedHint:
    "This Provider was installed before source tracking. Re-link it to a configured source to confirm where it comes from.",
  sourceListingDelisted: "Delisted by source",
  sourceListingAddressChanged: "Manifest address changed",
  sourceListingAmbiguous: "Multiple matches",
  installedDelistedHint:
    "The source no longer lists this Provider. You can still update it from its saved manifest, or re-link it to another source.",
  installedAddressChangedHint:
    "The source now lists a different manifest address for this Provider. Re-link it to use the verified new manifest.",
  installedAmbiguousHint:
    "The source lists multiple matching Providers. Re-link to a verified source to confirm which manifest to use.",
  restoredSourceMessage: (sourceName) => `Source restored: ${sourceName}`,
  relinkDialogTitle: "Re-link provider source",
  relinkDialogDescription: (count) =>
    `Move the ${count} account${count === 1 ? "" : "s"} in this group to the selected source? Account settings stay unchanged; the manifest and script will be replaced.`,
  relinkTargetLabel: "Target source",
  relinkNoTargets:
    "No other source offers a verified manifest for this provider.",
  relinkCurrentSource: "Current source",
  relinkNewSource: "New source",
  relinkSourceAddress: "Source address",
  relinkManifestAddress: "Manifest address",
  relinkNoAddress: "Not recorded",
  relinkVersion: "Version",
  relinkPermissions: "Permissions",
  relinkNoPermissions: "Not declared",
  relinkPermissionsUnionNote:
    "Installed accounts declare different permissions; showing their union.",
  relinkPermissionsMissing:
    "The installed manifest or its permissions could not be loaded for at least one account. Re-linking is disabled until all installed manifests are available.",
  relinkCredentialWarning:
    "The new Provider script can access the credentials configured for these accounts.",
  relinkAffectedAccounts: "Affected accounts",
  relinkConfirm: "Re-link",
  relinkMigrating: "Re-linking...",
  relinkResult: (migrated, skipped, failed) =>
    `Re-link complete: ${migrated} migrated, ${skipped} skipped, ${failed} failed.`,
  relinkFailed: (name, error) => `${name}: ${error}`,
  accountCountShort: (count) => `${count} account${count === 1 ? "" : "s"}`,
  versionLabel: "Version",
  sourceLabel: "Source"
};

const zhCN: ProviderCatalogCopy = {
  searchPlaceholder: "搜索提供方",
  allSources: "全部来源",
  sourceFilterLabel: "来源",
  noMatchingProviders: "没有符合当前筛选的提供方",
  clearFilters: "清除筛选",
  sourceStatusOk: "已加载",
  sourceStatusCache: "缓存",
  sourceStatusStale: "缓存 · 刷新失败",
  sourceStatusError: "加载失败",
  sourceStatusDisabled: "已停用",
  sourceUrlEmpty: "来源 URL 为空",
  sourceDisabledHint: "启用此来源后可查看其提供方。",
  noSources: "尚未配置来源。可以添加来源，或在下方通过 manifest URL 安装提供方。",
  refreshSource: "刷新来源",
  refreshingSource: "正在刷新...",
  refreshSourceFailed: "刷新此来源失败",
  collapseSource: (name) => `折叠来源 ${name}`,
  expandSource: (name) => `展开来源 ${name}`,
  sourceProvidersCount: (count) => `${count} 个提供方`,
  allInstalled: "全部已安装",
  showSharedProviders: (count) => `查看此来源与其他来源共有的 ${count} 个提供方`,
  updateProvider: (count) => (count > 1 ? `更新提供方（${count}）` : "更新提供方"),
  applyUpdatesConfirmTitle: "应用提供方更新",
  applyUpdatesConfirmBody: (count) =>
    `更新这组账号中的 ${count} 个账号？账号设置保持不变。`,
  confirmApplyUpdates: (count) => `应用 ${count} 个更新`,
  updateCheckFailedFor: (name, message) => `${name}：更新检查失败。${message}`,
  updateCheckFailedGeneric: "更新检查失败",
  restoreSource: "恢复来源",
  relinkSource: "重新关联",
  sourceMissing: "来源已移除",
  sourceDisabled: "来源已停用",
  sourceUnavailable: "来源暂时不可用",
  sourceAddressChanged: "来源地址已变更",
  sourceUnconfirmed: "历史来源待确认",
  installedSourceRemovedHint:
    "这组账号对应的来源已被移除。仍可手动更新；可以恢复来源，或将账号重新关联到其他来源。",
  installedSourceDisabledHint:
    "这组账号对应的来源已停用。可以恢复该来源，或将账号重新关联到其他来源。",
  installedSourceUnavailableHint:
    "这组账号对应的来源暂时不可用。仍可手动更新；可稍后重试，或将账号重新关联到其他来源。",
  installedSourceChangedHint:
    "已配置的来源地址不再匹配这组账号。在重新关联到已验证来源之前，账号仍使用已保存的清单。",
  installedUnconfirmedHint:
    "此提供方安装于来源跟踪功能之前。可以重新关联到已配置的来源以确认其归属。",
  sourceListingDelisted: "远端已下架",
  sourceListingAddressChanged: "清单地址已变更",
  sourceListingAmbiguous: "匹配不唯一",
  installedDelistedHint:
    "来源中已不再列出此提供方。仍可按已保存的清单更新，或重新关联到其他来源。",
  installedAddressChangedHint:
    "来源中此提供方的清单地址已变化。重新关联后将使用已验证的新清单。",
  installedAmbiguousHint:
    "来源中找到多个匹配的提供方。请重新关联到已验证来源以确认要使用的清单。",
  restoredSourceMessage: (sourceName) => `已恢复来源：${sourceName}`,
  relinkDialogTitle: "重新关联提供方来源",
  relinkDialogDescription: (count) =>
    `将这组 ${count} 个账号重新关联到所选来源？账号设置保持不变，但会替换 manifest 与脚本。`,
  relinkTargetLabel: "目标来源",
  relinkNoTargets: "其他来源中没有可验证的此提供方清单。",
  relinkCurrentSource: "当前来源",
  relinkNewSource: "新来源",
  relinkSourceAddress: "来源地址",
  relinkManifestAddress: "清单地址",
  relinkNoAddress: "未记录",
  relinkVersion: "版本",
  relinkPermissions: "权限",
  relinkNoPermissions: "未声明",
  relinkPermissionsUnionNote:
    "已安装账号声明的权限不一致，此处显示并集。",
  relinkPermissionsMissing:
    "至少有一个账号的已安装清单或权限无法读取。加载全部已安装清单后才能重新关联。",
  relinkCredentialWarning: "新提供方脚本可以访问这些账号已配置的凭据。",
  relinkAffectedAccounts: "受影响账号",
  relinkConfirm: "重新关联",
  relinkMigrating: "正在重新关联...",
  relinkResult: (migrated, skipped, failed) =>
    `重新关联完成：已迁移 ${migrated} 个，跳过 ${skipped} 个，失败 ${failed} 个。`,
  relinkFailed: (name, error) => `${name}：${error}`,
  accountCountShort: (count) => `${count} 个账号`,
  versionLabel: "版本",
  sourceLabel: "来源"
};

const copies: Record<ResolvedLanguage, ProviderCatalogCopy> = {
  en,
  "zh-CN": zhCN
};

export function providerCatalogCopy(language: ResolvedLanguage): ProviderCatalogCopy {
  return copies[language];
}
