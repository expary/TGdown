<script setup lang="tsx">
import { reactive, ref, onMounted, unref, computed } from 'vue'
import { Form, FormSchema } from '@/components/Form'
import { useI18n } from '@/hooks/web/useI18n'
import { ElCheckbox, ElInput, ElImage } from 'element-plus'
import { useForm } from '@/hooks/web/useForm'
import { PostLogin, GetAdminRole } from '@/api/login'
import { usePermissionStore } from '@/store/modules/permission'
import { useRouter } from 'vue-router'
import { loginRedirect } from '@/router/login'
import type { RouteRecordRaw } from 'vue-router'
import { UserLoginParamType, CodeData } from '@/api/login/types'
import { useValidator } from '@/hooks/web/useValidator'
import { useUserStore } from '@/store/modules/user'
import { useCaptchaStore } from '@/store/modules/captcha'
import { BaseButton } from '@/components/Button'
import { role_permission_list } from '@/api/roleapi'
const { required } = useValidator()

const userStore = useUserStore()
const captchaStore = useCaptchaStore()
const permissionStore = usePermissionStore()

const { currentRoute, addRoute, replace } = useRouter()

const { t } = useI18n()

const captchaData = ref<CodeData | null>(null)
// Only show the captcha after the server explicitly enables it. A failed settings
// request must not mount an empty image or leave hidden required fields behind.
const captchaOnOff = computed(() => captchaData.value?.captcha_on_off === true)

const rules = computed(() => ({
  username: [required()],
  password: [required()],
  ...(captchaOnOff.value ? { captcha: [required()] } : {})
}))

const getCodeLoading = ref(false)
const getCode = async () => {
  getCodeLoading.value = true
  try {
    const response = await captchaStore.refreshCaptcha()
    captchaData.value = response.data
  } catch {
    captchaData.value = null
  } finally {
    getCodeLoading.value = false
  }
}
const schema = reactive<FormSchema[]>([
  {
    field: 'title',
    colProps: {
      span: 24
    },
    formItemProps: {
      slots: {
        default: () => {
          return <h2 class="text-2xl font-bold text-center w-[100%]">{t('login.login')}</h2>
        }
      }
    }
  },
  {
    field: 'username',
    label: t('login.username'),
    component: 'Input',
    colProps: {
      span: 24
    },
    componentProps: {
      placeholder: t('login.usernamePlaceholder')
    }
  },
  {
    field: 'password',
    label: t('login.password'),
    component: 'InputPassword',
    colProps: {
      span: 24
    },
    componentProps: {
      style: {
        width: '100%'
      },
      placeholder: t('login.passwordPlaceholder')
    }
  },
  {
    field: 'captcha',
    label: t('login.code'),
    component: 'Input',
    colProps: {
      span: 24
    },
    // 验证码关闭时隐藏整个表单项
    get remove() {
      return !captchaOnOff.value
    },
    formItemProps: {
      slots: {
        default: (formData) => {
          return (
            <div class="w-[100%] flex items-center">
              <ElInput v-model={formData.captcha} placeholder={t('login.codePlaceholder')} />
              <div class="flex shrink-0 cursor-pointer" onClick={getCode}>
                <ElImage
                  src={captchaData.value?.img || ''}
                  fit="contain"
                  class="ml-10px w-96px h-40px"
                />
              </div>
            </div>
          )
        }
      }
    }
  },
  {
    field: 'tool',
    colProps: {
      span: 24
    },
    formItemProps: {
      slots: {
        default: () => {
          return <ElCheckbox v-model={remember.value} label={t('login.remember')} size="small" />
        }
      }
    }
  },
  {
    field: 'login',
    colProps: {
      span: 24
    },
    formItemProps: {
      slots: {
        default: () => {
          return (
            <BaseButton loading={loading.value} type="primary" class="w-[100%]" onClick={signIn}>
              {t('login.login')}
            </BaseButton>
          )
        }
      }
    }
  }
])

const remember = ref(userStore.getRememberMe)

const initLoginInfo = () => {
  const loginInfo = userStore.getLoginInfo
  if (loginInfo) {
    setValues({ username: loginInfo.username })
  }
}
onMounted(() => {
  initLoginInfo()
  void getCode()
})

const { formRegister, formMethods } = useForm()
const { getFormData, getElFormExpose, setValues } = formMethods

const loading = ref(false)

const returnToPage = () => {
  const redirect = loginRedirect(currentRoute.value.query.redirect)
  return replace(redirect || permissionStore.addRouters[0]?.path || '/')
}

// 登录
const signIn = async () => {
  const formRef = await getElFormExpose()
  await formRef?.validate(async (isValid) => {
    if (isValid) {
      loading.value = true
      const formData = await getFormData<UserLoginParamType>()
      // 验证码关闭时不提交验证码相关字段，避免后端按空验证码拒绝
      if (captchaOnOff.value && captchaData.value) {
        formData.captchaid = captchaData.value.uuid
      } else {
        formData.captchaid = ''
        formData.captcha = ''
      }
      formData.client_id = captchaStore.clientId
      try {
        const res = await PostLogin(formData)
        if (res) {
          if (unref(remember)) {
            userStore.setLoginInfo({ username: formData.username })
          } else {
            userStore.setLoginInfo(undefined)
          }
          userStore.setRememberMe(unref(remember))

          userStore.setUserToken(res.data.token)
          userStore.setUserInfo(res.data.userinfo)
          await getRole()
        }
      } catch {
        // The request interceptor shows the error. Keep the original destination for a retry.
      } finally {
        loading.value = false
      }
    }
  })
}

// 获取角色信息
const getRole = async () => {
  const res = await GetAdminRole()
  if (res) {
    const routers = res.data || []

    userStore.setRoleRouters(routers)
    permissionStore.generateRoutes(routers)
    permissionStore.getAddRouters.forEach((route) => {
      addRoute(route as RouteRecordRaw) // 动态添加可访问路由表
    })
    permissionStore.setIsAddRouters(true)
    const permission = await role_permission_list()
    permissionStore.setPermissions(permission.data)
    await returnToPage()
  }
}
</script>

<template>
  <Form
    :schema="schema"
    :rules="rules"
    :validate-on-rule-change="false"
    label-position="top"
    hide-required-asterisk
    size="large"
    @register="formRegister"
  />
</template>
