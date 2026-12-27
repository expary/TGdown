<script setup lang="tsx">
import { onBeforeUnmount, reactive, ref, unref, watch } from 'vue'
import { GetTgAccountList, AddTgAccount, EditTgAccount, DelTgAccount } from '@/api/tgaccount'
import type { TgAccountType } from '@/api/tgaccount'
import { accountTitle } from '@/api/tgaccount/names'
import { useTable } from '@/hooks/web/useTable'
import { Table, TableColumn } from '@/components/Table'
import { Search } from '@/components/Search'
import { FormSchema } from '@/components/Form'
import { ContentWrap } from '@/components/ContentWrap'
import { Dialog } from '@/components/Dialog'
import { BaseButton } from '@/components/Button'
import { ElTag, ElMessageBox, ElMessage } from 'element-plus'
import Write from './components/Write.vue'

let active = true
let listGeneration = 0

const { tableRegister, tableState, tableMethods } = useTable({
  fetchDataApi: async () => {
    const generation = ++listGeneration
    const res = await GetTgAccountList({
      page_num: unref(page_num),
      page_size: unref(page_size),
      ...unref(searchParams)
    })
    if (!active || generation !== listGeneration) throw new Error('Discarded stale account list')
    return {
      list: res.data.list || [],
      total: res.data.total
    }
  }
})

const { dataList, loading, total, page_size, page_num } = tableState
const { getList } = tableMethods

onBeforeUnmount(() => {
  active = false
  listGeneration++
})

/** 账号类型：tg=个人账号（读取下载） bot=机器人（上传） */
const typeMap: Record<string, { label: string; tag: 'success' | 'warning' }> = {
  tg: { label: 'TG 账号', tag: 'success' },
  bot: { label: '机器人', tag: 'warning' }
}

const tableColumns = reactive<TableColumn[]>([
  { field: 'index', label: '序号', type: 'index' },
  {
    field: 'name',
    label: '账号名称',
    slots: {
      default: (data: any) => <span class="font-600">{accountTitle(data.row)}</span>
    }
  },
  {
    field: 'account_type',
    label: '类型',
    slots: {
      default: (data: any) => {
        const t = typeMap[data.row.account_type] || { label: data.row.account_type, tag: 'info' }
        return <ElTag type={t.tag as any}>{t.label}</ElTag>
      }
    }
  },
  {
    field: 'phone',
    label: '手机号',
    slots: {
      default: (data: any) => <span>{data.row.phone || '—'}</span>
    }
  },
  {
    field: 'api_id',
    label: 'API ID',
    slots: {
      default: (data: any) => <span>{data.row.api_id || '—'}</span>
    }
  },
  {
    field: 'bot_token',
    label: 'Bot Token',
    slots: {
      default: (data: any) => <span class="font-mono text-12px">{data.row.bot_token || '—'}</span>
    }
  },
  {
    field: 'status',
    label: '状态',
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
    slots: {
      default: (data: any) => <span>{data.row.last_login_at || '未登录'}</span>
    }
  },
  {
    field: 'remark',
    label: '备注',
    slots: {
      default: (data: any) => <span>{data.row.remark || '—'}</span>
    }
  },
  {
    field: 'action',
    label: '操作',
    width: 200,
    slots: {
      default: (data: any) => {
        const row = data.row as TgAccountType
        return (
          <>
            <BaseButton type="primary" size="small" onClick={() => action(row, 'edit')}>
              编辑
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
  },
  {
    field: 'account_type',
    label: '类型',
    component: 'Select',
    componentProps: {
      options: [
        { label: 'TG 账号', value: 'tg' },
        { label: '机器人', value: 'bot' }
      ],
      clearable: true
    }
  }
])

const searchParams = ref({})
const setSearchParams = (data: any) => {
  searchParams.value = data
  getList()
}

const dialogVisible = ref(false)
const dialogTitle = ref('')
const actionType = ref<'add' | 'edit'>('add')
const currentRow = ref<Partial<TgAccountType>>({})
const writeRef = ref<any>()
const saveLoading = ref(false)
let dialogGeneration = 0
watch(dialogVisible, () => dialogGeneration++, { flush: 'sync' })

/** 打开新增/编辑弹窗 */
const action = (row: Partial<TgAccountType>, type: 'add' | 'edit') => {
  if (saveLoading.value) return
  dialogGeneration++
  dialogTitle.value = type === 'edit' ? '编辑账号' : '新增账号'
  actionType.value = type
  currentRow.value = row
  dialogVisible.value = true
}

const addAction = () => {
  action(
    {
      account_type: 'tg',
      name: '',
      api_id: 0,
      api_hash: '',
      bot_token: '',
      phone: '',
      status: '0',
      remark: ''
    },
    'add'
  )
}

const save = async () => {
  if (saveLoading.value || !dialogVisible.value) return
  const generation = dialogGeneration
  const type = actionType.value
  const id = currentRow.value.id
  const isCurrent = () => active && generation === dialogGeneration
  saveLoading.value = true
  try {
    const formData = await unref(writeRef)?.submit()
    if (!formData || !isCurrent()) return
    if (type === 'edit') {
      await EditTgAccount({ ...formData, id: id as string })
      if (!active) return
      ElMessage.success('修改成功')
    } else {
      await AddTgAccount(formData)
      if (!active) return
      ElMessage.success('新增成功')
    }
    if (isCurrent()) dialogVisible.value = false
    await getList()
  } catch (error: any) {
    if (active) ElMessage.error(error?.response?.data?.message || error?.message || '保存失败')
  } finally {
    saveLoading.value = false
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
  <ContentWrap>
    <Search :schema="searchSchema" @reset="setSearchParams" @search="setSearchParams" />
    <div class="mb-10px">
      <BaseButton type="primary" @click="addAction()">新增账号</BaseButton>
    </div>
    <Table
      v-model:page-size="page_size"
      v-model:current-page="page_num"
      :columns="tableColumns"
      :data="dataList"
      :loading="loading"
      :pagination="{ total }"
      @register="tableRegister"
    />
    <Dialog v-model="dialogVisible" :title="dialogTitle" max-height="600px">
      <Write
        v-if="dialogVisible"
        ref="writeRef"
        :key="[actionType, currentRow.id || 'new'].join(':')"
        :current-row="currentRow"
        :action-type="actionType"
      />
      <template #footer>
        <BaseButton :disabled="saveLoading" @click="dialogVisible = false">取消</BaseButton>
        <BaseButton type="primary" :loading="saveLoading" @click="save">确定</BaseButton>
      </template>
    </Dialog>
  </ContentWrap>
</template>
