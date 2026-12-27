<script setup lang="tsx">
import { Form, FormSchema } from '@/components/Form'
import { useForm } from '@/hooks/web/useForm'
import { PropType, computed, ref, watch } from 'vue'
import { useValidator } from '@/hooks/web/useValidator'
import { ElAlert, ElRadio, ElRadioGroup } from 'element-plus'

const { required } = useValidator()

const props = defineProps({
  currentRow: {
    type: Object as PropType<any>,
    default: () => null
  },
  actionType: {
    type: String as PropType<'add' | 'edit'>,
    default: 'add'
  }
})

/** 当前表单中的账号类型，用于动态决定哪些字段必填 */
const currentType = ref<string>('tg')

// 个人账号可使用全局 API 凭据并扫码登录，编辑时仅提交显式输入的新凭据。
const rules = computed(() => ({
  account_type: [required()],
  name: [{ ...required(), whitespace: true, max: 64 }],
  bot_token:
    currentType.value === 'bot' && props.actionType === 'add'
      ? [{ ...required(), whitespace: true }]
      : []
}))

const formSchema = ref<FormSchema[]>([
  {
    field: 'account_type',
    label: '账号类型',
    component: 'RadioGroup',
    value: 'tg',
    colProps: { span: 24 },
    componentProps: {
      options: [
        { label: 'TG 账号（读取下载）', value: 'tg' },
        { label: '机器人（上传）', value: 'bot' }
      ]
    },
    formItemProps: {
      slots: {
        default: (formData) => {
          return (
            <div class="w-[100%]">
              <ElRadioGroup
                v-model={formData.account_type}
                disabled={props.actionType === 'edit'}
                onChange={(v: any) => (currentType.value = v)}
              >
                <ElRadio value="tg">TG 账号（读取下载）</ElRadio>
                <ElRadio value="bot">机器人（上传）</ElRadio>
              </ElRadioGroup>
              <ElAlert
                type="info"
                show-icon={false}
                class="mt-8px"
                title={
                  formData.account_type === 'bot'
                    ? '机器人账号用于「上传」：把下载好的媒体文件发送到指定频道或群组。'
                    : 'TG 账号用于「读取与下载」：登录个人账号后可读取已加入的频道/群组并下载媒体。'
                }
              />
            </div>
          )
        }
      }
    }
  },
  {
    field: 'name',
    label: '账号名称',
    component: 'Input',
    componentProps: {
      placeholder: '便于区分的备注名，如：我的主号、上传机器人'
    }
  },
  {
    field: 'phone',
    label: '手机号',
    component: 'Input',
    componentProps: {
      placeholder: '国际格式，如 +8613800138000'
    }
  },
  {
    field: 'api_id',
    label: 'API ID',
    component: 'InputNumber',
    componentProps: {
      min: 0,
      controlsPosition: 'right',
      class: 'w-[100%]'
    }
  },
  {
    field: 'api_hash',
    label: 'API Hash',
    component: 'Input',
    componentProps: {
      placeholder: '选填，留空使用全局 API 凭据',
      type: 'password',
      showPassword: true
    }
  },
  {
    field: 'bot_token',
    label: 'Bot Token',
    component: 'Input',
    componentProps: {
      placeholder: '由 @BotFather 下发；编辑时留空表示不更换',
      type: 'password',
      showPassword: true
    }
  },
  {
    field: 'status',
    label: '状态',
    component: 'Select',
    componentProps: {
      options: [
        { label: '正常', value: '0' },
        { label: '停用', value: '1' }
      ]
    }
  },
  {
    field: 'remark',
    label: '备注',
    component: 'Input',
    componentProps: {
      type: 'textarea',
      rows: 2,
      placeholder: '选填'
    },
    colProps: { span: 24 }
  }
])

const { formRegister, formMethods } = useForm()
const { setValues, getFormData, getElFormExpose } = formMethods

const submit = async () => {
  const elForm = await getElFormExpose()
  const valid = await elForm?.validate().catch(() => false)
  if (valid) {
    const formData = await getFormData()
    const accountType =
      props.actionType === 'edit' ? props.currentRow?.account_type : currentType.value
    const apiHash = String(formData.api_hash || '').trim()
    const botToken = String(formData.bot_token || '').trim()
    return {
      id: props.actionType === 'edit' ? props.currentRow?.id : undefined,
      account_type: accountType,
      name: String(formData.name || '').trim(),
      phone: String(formData.phone || '').trim(),
      api_id: formData.api_id || 0,
      ...(apiHash ? { api_hash: apiHash } : {}),
      ...(botToken ? { bot_token: botToken } : {}),
      status: formData.status,
      remark: formData.remark || ''
    }
  }
}

watch(
  () => props.currentRow,
  (currentRow) => {
    if (!currentRow) return
    currentType.value = currentRow.account_type || 'tg'
    setValues({
      account_type: currentType.value,
      name: currentRow.local_name || currentRow.name || '',
      phone: currentRow.phone || '',
      api_id: currentRow.api_id || 0,
      api_hash: props.actionType === 'edit' ? '' : currentRow.api_hash || '',
      bot_token: props.actionType === 'edit' ? '' : currentRow.bot_token || '',
      status: currentRow.status || '0',
      remark: currentRow.remark || ''
    })
  },
  { deep: true, immediate: true }
)

defineExpose({
  submit
})
</script>

<template>
  <Form :rules="rules" @register="formRegister" :schema="formSchema" />
</template>
