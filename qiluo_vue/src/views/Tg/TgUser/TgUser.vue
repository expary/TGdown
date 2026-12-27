<script setup lang="tsx">
import { onBeforeUnmount, reactive, ref, unref, watch } from 'vue'
import { GetTgAccountList, AddTgAccount, DelTgAccount } from '@/api/tgaccount'
import type { TgAccountType } from '@/api/tgaccount'
import { accountTitle } from '@/api/tgaccount/names'
import { GetTgProfile } from '@/api/tglogin'
import type { TgProfile } from '@/api/tglogin'
import { useTable } from '@/hooks/web/useTable'
import { Table, TableColumn } from '@/components/Table'
import { Search } from '@/components/Search'
import { FormSchema } from '@/components/Form'
import TgPage from '@/views/Tg/components/TgPage.vue'
import { BaseButton } from '@/components/Button'
import { ElTag, ElAlert, ElMessageBox, ElMessage, ElAvatar } from 'element-plus'
import LoginDialog from './components/LoginDialog.vue'
import GroupsDialog from './components/GroupsDialog.vue'

let active = true
let listGeneration = 0

const { tableRegister, tableState, tableMethods } = useTable({
  fetchDataApi: async () => {
    const generation = ++listGeneration
    const res = await GetTgAccountList({
      page_num: unref(page_num),
      page_size: unref(page_size),
      ...unref(searchParams),
      account_type: 'tg'
    })
    if (!active || generation !== listGeneration) throw new Error('Discarded stale account list')
    return {
      list: res.data.list || [],
      total: res.data.total
    }
  }
})

const { dataList, loading, loadError, total, page_size, page_num } = tableState
const { getList } = tableMethods

const profiles = ref<Record<string, TgProfile>>({})
const pendingProfiles = new Map<string, number>()
let profileGeneration = 0
const creatingAccount = ref(false)

const loadProfile = async (row: TgAccountType) => {
  if (
    row.account_type !== 'tg' ||
    row.status !== '0' ||
    !(row.session_path || row.last_login_at) ||
    pendingProfiles.has(row.id) ||
    profiles.value[row.id]
  )
    return
  pendingProfiles.set(row.id, profileGeneration)
  const generation = profileGeneration
  try {
    const res = await GetTgProfile({ id: row.id })
    if (generation === profileGeneration && res?.data) profiles.value[row.id] = res.data
  } catch {
    // Accounts without a valid active session keep the initial fallback.
  } finally {
    if (pendingProfiles.get(row.id) === generation) pendingProfiles.delete(row.id)
  }
}

watch(
  dataList,
  (rows) => {
    for (const row of rows as TgAccountType[]) void loadProfile(row)
  },
  { immediate: true }
)

onBeforeUnmount(() => {
  active = false
  listGeneration++
  profileGeneration++
})

const displayName = (row: TgAccountType) => accountTitle(row, profiles.value[row.id]?.display_name)

const onLoggedIn = (id: string) => {
  profileGeneration++
  pendingProfiles.clear()
  delete profiles.value[id]
  void getList()
}

const tableColumns = reactive<TableColumn[]>([
  {
    field: 'index',
    label: '序号',
    width: 100,
    slots: {
      default: (data: any) => {
        const row = data.row as TgAccountType
        const profile = profiles.value[row.id]
        return (
          <div class="flex items-center gap-8px">
            <span>{data.$index + 1}</span>
            <ElAvatar size={32} src={profile?.avatar_data_url || undefined}>
              {(displayName(row) || '?').slice(0, 1)}
            </ElAvatar>
          </div>
        )
      }
    }
  },
  {
    field: 'name',
    label: '账号名称',
    minWidth: 150,
    slots: {
      default: (data: any) => {
        const row = data.row as TgAccountType
        return <span class="font-600 truncate">{displayName(row)}</span>
      }
    }
  },
  {
    field: 'phone',
    label: '手机号',
    minWidth: 147,
    slots: {
      default: (data: any) => (
        <span>{profiles.value[data.row.id]?.phone || data.row.phone || '—'}</span>
      )
    }
  },
  {
    field: 'status',
    label: '状态',
    minWidth: 78,
    slots: {
      default: (data: any) =>
        data.row.status === '0' ? (
          <ElTag type="success">正常</ElTag>
        ) : (
          <ElTag type="danger">停用</ElTag>
        )
    }
  },
  {
    field: 'last_login_at',
    label: '最近登录',
    minWidth: 168,
    slots: {
      default: (data: any) => <span>{data.row.last_login_at || '未登录'}</span>
    }
  },
  {
    field: 'remark',
    label: '备注',
    minWidth: 95,
    slots: {
      default: (data: any) => <span>{data.row.remark || '—'}</span>
    }
  },
  {
    field: 'action',
    label: '操作',
    width: 222,
    fixed: 'right',
    slots: {
      default: (data: any) => {
        const row = data.row as TgAccountType
        return (
          <>
            <BaseButton type="success" size="small" onClick={() => openLogin(row)}>
              登录
            </BaseButton>
            <BaseButton size="small" class="ml-8px" onClick={() => openGroups(row)}>
              查看群组
            </BaseButton>
            <BaseButton
              type="danger"
              size="small"
              class="ml-8px"
              loading={deletingIds.has(row.id)}
              onClick={() => delAction(row)}
            >
              删除
            </BaseButton>
          </>
        )
      }
    }
  }
])

const searchSchema = reactive<FormSchema[]>([
  {
    field: 'name',
    label: '账号名称',
    component: 'Input'
  }
])

const searchParams = ref({})
const setSearchParams = (data: any) => {
  searchParams.value = data
  if (page_num.value === 1) void getList()
  else page_num.value = 1
}

/** 登录弹窗 */
const loginRef = ref<any>()
const groupsRef = ref<any>()
const openGroups = (row: any) => {
  groupsRef.value?.open(row.id, displayName(row))
}
const openLogin = (row: any) => {
  loginRef.value?.open(row.id, displayName(row))
}

const addAction = async () => {
  if (creatingAccount.value) return
  creatingAccount.value = true
  try {
    const res = await AddTgAccount({ account_type: 'tg' })
    if (!active) return
    const matched = String(res?.data || '').match(/id:\s*(\d+)\s*$/)
    if (!matched) {
      ElMessage.error('账号已创建，但未能读取账号编号，请刷新后从列表登录')
      await getList()
      return
    }
    await getList()
    if (active) loginRef.value?.open(matched[1], accountTitle({ id: matched[1] }))
  } catch (error: any) {
    if (active) ElMessage.error(error?.response?.data?.message || error?.message || '新增账号失败')
  } finally {
    creatingAccount.value = false
  }
}

const deletingIds = reactive(new Set<string>())
const delAction = async (row: TgAccountType) => {
  if (deletingIds.has(row.id)) return
  deletingIds.add(row.id)
  try {
    try {
      await ElMessageBox.confirm('确认删除该账号吗？删除后不可恢复。', '删除账号', {
        confirmButtonText: '确定',
        cancelButtonText: '取消',
        type: 'warning'
      })
    } catch {
      return
    }
    if (!active) return
    await DelTgAccount({ id: row.id })
    if (!active) return
    ElMessage.success('删除成功')
    await getList()
  } catch (error: any) {
    if (active) ElMessage.error(error?.response?.data?.message || error?.message || '删除失败')
  } finally {
    deletingIds.delete(row.id)
  }
}
</script>

<template>
  <TgPage
    title="TG 个人账号"
    description="登录个人账号后，即可查看已加入的群组与频道，并用于创建下载任务。"
    icon="vi-ep:user"
  >
    <template #actions>
      <BaseButton type="primary" :loading="creatingAccount" @click="addAction()">
        新增账号
      </BaseButton>
    </template>
    <Search
      :schema="searchSchema"
      :search-loading="loading"
      :reset-loading="loading"
      @reset="setSearchParams"
      @search="setSearchParams"
    />
    <ElAlert
      v-if="loadError"
      :title="loadError"
      :description="
        dataList.length ? '当前显示上次成功加载的数据，请重试获取最新结果。' : undefined
      "
      type="error"
      show-icon
      :closable="false"
      class="mb-16px"
    >
      <BaseButton :loading="loading" size="small" @click="getList">重新加载</BaseButton>
    </ElAlert>
    <Table
      v-if="!loadError || dataList.length"
      v-model:page-size="page_size"
      v-model:current-page="page_num"
      empty-text="暂无个人账号，可新增账号并完成登录，或调整筛选条件"
      :columns="tableColumns"
      :data="dataList"
      :loading="loading"
      :pagination="{ total, pagerCount: 5 }"
      @register="tableRegister"
    />
    <LoginDialog ref="loginRef" @success="onLoggedIn" />
    <GroupsDialog ref="groupsRef" />
  </TgPage>
</template>
