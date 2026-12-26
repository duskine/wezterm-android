//! Android rendering host for wezterm-android.
//!
//! Kotlin's `SurfaceHost` hands us the `Surface`/ANativeWindow. Vulkan (ash)
//! is primary; OpenGL ES (glow + EGL) is the fallback. Shaders are compiled
//! to SPIR-V at build time (glslang build-dependency) and embedded, so there
//! is no runtime shader compiler. GLES uses the GLSL ES 3.00 source embedded
//! by build.rs.
//!
//! Phase 2 renders a fullscreen gradient triangle; phase 4 swaps the fragment
//! output for WezTerm cell data and drives frames from the terminal.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use jni::objects::{JClass, JObject};
use jni::sys::jobject;
use glow::HasContext;

mod shaders {
    include!(concat!(env!("OUT_DIR"), "/shaders.rs"));
}

use ash::vk;
use ash::extensions::khr::swapchain::Device as SwapchainDev;

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(env: *mut c_void, surface: jobject) -> *mut c_void;
    fn ANativeWindow_acquire(window: *mut c_void) -> *mut c_void;
    fn ANativeWindow_release(window: *mut c_void);
    fn ANativeWindow_getWidth(window: *mut c_void) -> i32;
    fn ANativeWindow_getHeight(window: *mut c_void) -> i32;
}

fn cstr(s: &'static str) -> &'static CStr {
    CStr::from_bytes_with_nul(concat!(s, "\0").as_bytes()).expect("valid C string")
}

/// Embedded SPIR-V bytes -> words. SPIR-V is little-endian u32 words and
/// Android is little-endian; the static from include_bytes! is aligned.
fn spv_words(bytes: &[u8]) -> &[u32] {
    debug_assert_eq!(bytes.len() % 4, 0);
    unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u32, bytes.len() / 4) }
}

// ---------------------------------------------------------------------------
// Vulkan (ash)
// ---------------------------------------------------------------------------

struct VulkanRenderer {
    _entry: ash::Entry,
    instance: ash::Instance,
    android: ash::ext::android_surface::Instance,
    swapchain_ext: SwapchainDev,
    device: ash::Device,
    queue: vk::Queue,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    image_views: Vec<vk::ImageView>,
    render_pass: vk::RenderPass,
    framebuffers: Vec<vk::Framebuffer>,
    pipeline: vk::Pipeline,
    pool: vk::CommandPool,
    command_buffer: vk::CommandBuffer,
    image_available: vk::Semaphore,
    render_finished: vk::Semaphore,
    in_flight: vk::Fence,
    width: u32,
    height: u32,
}

const COLOR_FORMAT: vk::Format = vk::Format::R8G8B8A8_SRGB;

fn create_swapchain(
    device: &ash::Device,
    ext: &SwapchainDev,
    surface: vk::SurfaceKHR,
    extent: vk::Extent2D,
) -> Option<(vk::SwapchainKHR, Vec<vk::Image>)> {
    unsafe {
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface)
            .min_image_count(2)
            .image_format(COLOR_FORMAT)
            .image_color_space(vk::ColorSpaceKHR::SRGB)
            .image_extent(extent)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .present_mode(vk::PresentModeKHR::FIFO)
            .clipped(true);

        let mut swapchain = vk::SwapchainKHR::null();
        ext.fp()
            .create_swapchain_khr(device, &info, ptr::null(), &mut swapchain)
            .ok()?;

        let mut count = 0u32;
        ext.fp()
            .get_swapchain_images_khr(device, swapchain, &mut count, ptr::null_mut())
            .ok()?;
        let mut images = vec![vk::Image::null(); count as usize];
        ext.fp()
            .get_swapchain_images_khr(
                device,
                swapchain,
                &mut count,
                images.as_mut_ptr(),
            )
            .ok()?;
        Some((swapchain, images))
    }
}

fn create_image_view(
    device: &ash::Device,
    image: vk::Image,
    format: vk::Format,
) -> Result<vk::ImageView, vk::Result> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2)
        .format(format)
        .components(vk::ComponentMapping {
            r: vk::ComponentSwizzle::R,
            g: vk::ComponentSwizzle::G,
            b: vk::ComponentSwizzle::B,
            a: vk::ComponentSwizzle::A,
        })
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    device.create_image_view(&info, None)
}

fn create_framebuffer(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    view: vk::ImageView,
    width: u32,
    height: u32,
) -> Result<vk::Framebuffer, vk::Result> {
    let info = vk::FramebufferCreateInfo::default()
        .renderPass(render_pass)
        .attachmentCount(1)
        .pAttachments(&[view])
        .width(width)
        .height(height)
        .layers(1);
    device.create_framebuffer(&info, None)
}

fn make_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    layout: vk::PipelineLayout,
) -> Result<vk::Pipeline, ()> {
    let make_module = |words: &[u32]| {
        let info = vk::ShaderModuleCreateInfo::default()
            .code_size(words.len() * 4)
            .pCode(words.as_ptr());
        device.create_shader_module(&info, None).map_err(|_| ())
    };

    let vert_module = make_module(spv_words(&shaders::VERTEX_SPV))?;
    let frag_module = make_module(spv_words(&shaders::FRAGMENT_SPV))?;

    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageVertexFlags::VERTEX)
            .module(vert_module)
            .name(cstr("main")),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFragmentFlags::FRAGMENT)
            .module(frag_module)
            .name(cstr("main")),
    ];

    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly = vk::InputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::ViewportStateCreateInfo::default()
        .viewportCount(0)
        .scissorCount(0)
        .pViewports(ptr::null())
        .pScissors(ptr::null());
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygonMode(vk::PolygonMode::FILL)
        .lineWidth(1.0)
        .cullMode(vk::CullModeFlags::NONE)
        .frontFace(vk::FrontFace::COUNTER_CLOCKWISE)
        .depthClampEnable(false)
        .rasterizerDiscardEnable(false);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterizationSamples(vk::SampleCountFlags::TYPE_1);
    let color_blend = vk::PipelineColorBlendAttachmentState::default()
        .colorWriteMask(
            vk::ColorComponentFlags::R
                | vk::ColorComponentFlags::G
                | vk::ColorComponentFlags::B
                | vk::ColorComponentFlags::A,
        );
    let color_blend_state =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&[color_blend]);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state = vk::PipelineDynamicStateCreateInfo::default()
        .dynamicStates(&dynamic_states);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertexInputState(&vertex_input)
        .inputAssemblyState(&input_assembly)
        .viewportState(&viewport_state)
        .rasterizationState(&rasterization)
        .multisampleState(&multisample)
        .colorBlendState(&color_blend_state)
        .dynamicState(&dynamic_state)
        .layout(&layout)
        .renderPass(render_pass)
        .subpass(0);

    let pipeline = device.create_graphics_pipeline(&info, None).map_err(|_| ());
    device.destroy_shader_module(vert_module, None);
    device.destroy_shader_module(frag_module, None);
    pipeline
}

impl VulkanRenderer {
    fn new(window: *mut c_void) -> Option<Box<Self>> {
        unsafe {
            let entry = ash::Entry::new().ok()?;
            let app_info = vk::ApplicationInfo::default()
                .application_name(cstr("wezterm-android"))
                .application_version(1)
                .engine_name(cstr("wezterm-android"))
                .engine_version(1)
                .api_version(vk::make_api_version(0, 1, 0));

            let instance_exts = [
                cstr("VK_KHR_swapchain").as_ptr(),
                cstr("VK_KHR_android_surface").as_ptr(),
            ];
            let instance_info = vk::InstanceCreateInfo::default()
                .application_info(&app_info)
                .enabled_extension_names(&instance_exts);
            let instance = ash::Instance::new(&entry, &instance_info, None).ok()?;
            let android = ash::ext::android_surface::Instance::new(&entry, &instance);

            let mut surface_info = vk::AndroidSurfaceCreateInfoKHR::default();
            surface_info.window = window;
            let mut surface = vk::SurfaceKHR::null();
            android
                .fp()
                .create_android_surface_khr(instance, &surface_info, ptr::null(), &mut surface)
                .ok()?;

            let physical_devices = instance.enumerate_physical_devices().ok()?;
            let physical = *physical_devices.first()?;
            let families = instance.get_physical_device_queue_family_properties(physical);
            let family = (0..families.len())
                .find(|&i| families[i].queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .ok()? as u32;

            let queue_info = vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_count(1);
            let device_exts = [cstr("VK_KHR_swapchain").as_ptr()];
            let device_info = vk::DeviceCreateInfo::default()
                .queue_create_infos(std::slice::from_ref(&queue_info))
                .enabled_extension_names(&device_exts);
            let device = instance.create_device(physical, &device_info, None).ok()?;
            let queue = device.get_device_queue(family, 0);
            let swapchain_ext = SwapchainDev::new(&instance, &device);

            let (w, h) = {
                let w = unsafe { ANativeWindow_getWidth(window) };
                let h = unsafe { ANativeWindow_getHeight(window) };
                if w <= 0 || h <= 0 {
                    return None;
                }
                (w as u32, h as u32)
            };

            let (swapchain, images) = create_swapchain(
                &device,
                &swapchain_ext,
                surface,
                vk::Extent2D { width: w, height: h },
            )?;

            let image_views: Result<Vec<vk::ImageView>, vk::Result> = images
                .iter()
                .map(|&image| create_image_view(&device, image, COLOR_FORMAT))
                .collect();
            let image_views = image_views.ok()?;

            let render_pass = {
                let attachment = vk::RenderPassAttachmentDescriptor::default()
                    .format(COLOR_FORMAT)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentLoadOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
                let color_ref = vk::AttachmentReference::default()
                    .attachment(0)
                    .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
                let subpass = vk::SubpassDescription::default()
                    .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                    .colorAttachmentCount(1)
                    .pColorAttachments(&[color_ref]);
                let dependency = vk::SubpassDependency::default()
                    .src_subpass(vk::SUBPASS_EXTERNAL)
                    .dstSubpass(0)
                    .srcStageMask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                    .dstStageMask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                    .srcAccessMask(vk::AccessFlags::empty())
                    .dstAccessMask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE);

                let info = vk::RenderPassCreateInfo::default()
                    .attachments(std::slice::from_ref(&attachment))
                    .subpasses(std::slice::from_ref(&subpass))
                    .dependencies(std::slice::from_ref(&dependency));
                device.create_render_pass(&info, None).ok()?
            };

            let layout = device
                .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None)
                .ok()?;
            let pipeline = make_pipeline(&device, render_pass, layout).ok()?;

            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(family)
                        .flags(vk::CommandPoolCreateFlags::empty()),
                    None,
                )
                .ok()?;

            let command_buffer = {
                let alloc_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1);
                let mut buffers = [vk::CommandBuffer::null()];
                device
                    .allocate_command_buffers(&alloc_info, &mut buffers)
                    .ok()?;
                buffers[0]
            };

            let image_available = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .ok()?;
            let render_finished = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                .ok()?;
            let in_flight = device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .ok()?;

            let framebuffers: Result<Vec<vk::Framebuffer>, vk::Result> = images
                .iter()
                .zip(&image_views)
                .map(|(&image, &view)| {
                    let _ = image;
                    create_framebuffer(
                        &device,
                        render_pass,
                        view,
                        w,
                        h,
                    )
                })
                .collect();
            let framebuffers = framebuffers.ok()?;

            Some(Box::new(VulkanRenderer {
                _entry: entry,
                instance,
                android,
                swapchain_ext,
                device,
                queue,
                surface,
                swapchain,
                images,
                image_views,
                render_pass,
                framebuffers,
                pipeline,
                pool,
                command_buffer,
                image_available,
                render_finished,
                in_flight,
                width: w,
                height: h,
            }))
        }
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn recreate(&mut self, width: u32, height: u32) -> bool {
        unsafe {
            if width == 0 || height == 0 {
                return false;
            }
            self.device.device_wait_idle();

            for &framebuffer in &self.framebuffers {
                self.device.destroy_framebuffer(framebuffer, None);
            }
            for &view in &self.image_views {
                self.device.destroy_image_view(view, None);
            }
            self.swapchain_ext
                .fp()
                .destroy_swapchain_khr(self.device, self.swapchain, ptr::null());

            let (swapchain, images) = match create_swapchain(
                &self.device,
                &self.swapchain_ext,
                self.surface,
                vk::Extent2D { width, height },
            ) {
                Some(pair) => pair,
                None => return false,
            };

            let image_views: Result<Vec<vk::ImageView>, vk::Result> = images
                .iter()
                .map(|&image| create_image_view(&self.device, image, COLOR_FORMAT))
                .collect();
            let image_views = match image_views {
                Ok(views) => views,
                Err(_) => return false,
            };

            let framebuffers: Result<Vec<vk::Framebuffer>, vk::Result> = images
                .iter()
                .zip(&image_views)
                .map(|(_, &view)| create_framebuffer(&self.device, self.render_pass, view, width, height))
                .collect();
            let framebuffers = match framebuffers {
                Ok(fbs) => fbs,
                Err(_) => return false,
            };

            self.swapchain = swapchain;
            self.images = images;
            self.image_views = image_views;
            self.framebuffers = framebuffers;
            self.width = width;
            self.height = height;
            true
        }
    }

    fn render(&mut self) -> bool {
        unsafe {
            let width = self.width;
            let height = self.height;
            if width == 0 || height == 0 {
                return false;
            }

            self.device.wait_for_fences(&[self.in_flight], true, u64::MAX);

            let mut image_index = 0u32;
            match self.swapchain_ext.fp().acquire_next_image_khr(
                self.device,
                self.swapchain,
                u64::MAX,
                self.image_available,
                ptr::null_mut(),
                &mut image_index,
            ) {
                vk::Result::SUCCESS => {}
                vk::Result::SUBOPTIMAL_KHR | vk::Result::ERROR_OUT_OF_DATE_KHR => {
                    return self.recreate(width, height);
                }
                _ => return false,
            }

            self.device.reset_fences(&[self.in_flight]);

            let begin_info =
                vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            self.device
                .begin_command_buffer(self.command_buffer, &begin_info);

            let render_pass_begin = vk::RenderPassBeginInfo::default()
                .render_pass(self.render_pass)
                .framebuffer(self.framebuffers[image_index as usize])
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D { width, height },
                })
                .clear_values(&[])
            self.device.cmd_begin_render_pass(
                self.command_buffer,
                &render_pass_begin,
                vk::SubpassContents::INLINE,
            );

            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let scissor = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D { width, height },
            };
            self.device.cmd_set_viewport(self.command_buffer, 0, &[viewport]);
            self.device.cmd_set_scissor(self.command_buffer, 0, &[scissor]);
            self.device.cmd_bind_pipeline(
                self.command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipeline,
            );
            self.device.cmd_draw(self.command_buffer, 3, 1, 0, 0);
            self.device.cmd_end_render_pass(self.command_buffer);
            self.device.end_command_buffer(self.command_buffer);

            let submit_info = vk::SubmitInfo::default()
                .wait_dst_stage_mask(&[vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT])
                .wait_semaphores(&[self.image_available])
                .command_buffers(&[self.command_buffer])
                .signal_semaphores(&[self.render_finished]);
            let _ = self.device.queue_submit(self.queue, &[submit_info], self.in_flight);

            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&[self.render_finished])
                .swapchains(&[self.swapchain])
                .image_indices(&[image_index]);
            match self
                .swapchain_ext
                .fp()
                .queue_present_khr(self.queue, &present_info)
            {
                vk::Result::SUCCESS => true,
                vk::Result::SUBOPTIMAL_KHR | vk::Result::ERROR_OUT_OF_DATE_KHR => {
                    self.recreate(width, height)
                }
                _ => false,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// OpenGL ES (glow + EGL) fallback
// ---------------------------------------------------------------------------

#[link(name = "EGL")]
extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> *const c_void;
}

struct GlesRenderer {
    display: egl::EGLDisplay,
    config: egl::EGLConfig,
    context: egl::EGLContext,
    surface: egl::EGLSurface,
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    width: i32,
    height: i32,
}

impl GlesRenderer {
    fn new(window: *mut c_void) -> Option<Box<Self>> {
        unsafe {
            let display = egl::get_display(egl::EGL_DEFAULT_DISPLAY)?;
            let mut major = 0;
            let mut minor = 0;
            if !egl::initialize(display, &mut major, &mut minor) {
                return None;
            }
            if !egl::bind_api(egl::OPENGL_ES_API) {
                return None;
            }

            // EGL_OPENGL_ES3_BIT is 0x00000040; the egl crate only defines
            // the ES2 bit, and glow needs ES 3.0 for gl_VertexID.
            let config_attribs = [0x3040, 0x00000040, egl::NONE];
            let config = egl::choose_config(display, &config_attribs, 1)?;

            let context_attribs = [egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE];
            let context =
                egl::create_context(display, config, ptr::null_mut(), &context_attribs)?;

            let surface = egl::create_window_surface(display, config, window, &[egl::NONE])?;
            if !egl::make_current(display, surface, surface, context) {
                return None;
            }

            let gl = glow::Context::from_loader_function_cstr(|name| {
                eglGetProcAddress(name.as_ptr())
            });
            let vertex = gl.create_shader(glow::VERTEX).ok()?;
            unsafe { gl.shader_source(vertex, shaders::VERTEX_GLSL); gl.compile_shader(vertex); }
            let fragment = gl.create_shader(glow::FRAGMENT).ok()?;
            unsafe { gl.shader_source(fragment, shaders::FRAGMENT_GLSL); gl.compile_shader(fragment); }
            let program = gl.create_program().ok()?;
            unsafe {
                gl.attach_shader(program, vertex);
                gl.attach_shader(program, fragment);
                gl.link_program(program);
                gl.delete_shader(vertex);
                gl.delete_shader(fragment);
            }
            gl.use_program(Some(program));

            let vao = gl.create_vertex_array().ok()?;
            gl.bind_vertex_array(Some(vao));

            let width = unsafe { ANativeWindow_getWidth(window) };
            let height = unsafe { ANativeWindow_getHeight(window) };
            if width <= 0 || height <= 0 {
                return None;
            }

            Some(Box::new(GlesRenderer {
                display,
                config,
                context,
                surface,
                gl,
                program,
                vao,
                width,
                height,
            }))
        }
    }

    fn width(&self) -> u32 {
        self.width as u32
    }

    fn height(&self) -> u32 {
        self.height as u32
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.width = width as i32;
        self.height = height as i32;
    }

    fn render(&mut self) -> bool {
        unsafe {
            if !egl::make_current(self.display, self.surface, self.surface, self.context) {
                return false;
            }
            self.gl.bind_vertex_array(Some(self.vao));
            self.gl.use_program(Some(self.program));
            self.gl.viewport(0, 0, self.width, self.height);
            self.gl.clear_color(0.05, 0.07, 0.12, 1.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            self.gl.draw_arrays(glow::TRIANGLES, 0, 3);
            egl::swap_buffers(self.display, self.surface)
        }
    }
}

// ---------------------------------------------------------------------------
// Backend selection + render thread
// ---------------------------------------------------------------------------

enum Renderer {
    Vulkan(Box<VulkanRenderer>),
    Gles(Box<GlesRenderer>),
}

impl Renderer {
    fn new(window: *mut c_void) -> Option<Box<Renderer>> {
        if let Some(vk) = VulkanRenderer::new(window) {
            return Some(Box::new(Renderer::Vulkan(vk)));
        }
        GlesRenderer::new(window).map(|gles| Box::new(Renderer::Gles(gles)))
    }

    fn width(&self) -> u32 {
        match self {
            Renderer::Vulkan(r) => r.width(),
            Renderer::Gles(r) => r.width(),
        }
    }

    fn height(&self) -> u32 {
        match self {
            Renderer::Vulkan(r) => r.height(),
            Renderer::Gles(r) => r.height(),
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        match self {
            Renderer::Vulkan(r) => {
                r.recreate(width, height);
            }
            Renderer::Gles(r) => r.resize(width, height),
        }
    }

    fn render(&mut self) -> bool {
        match self {
            Renderer::Vulkan(r) => r.render(),
            Renderer::Gles(r) => r.render(),
        }
    }
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static RENDERER: Mutex<Option<Box<Renderer>>> = Mutex::new(None);
static THREAD: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

fn render_loop() {
    while RUNNING.load(Ordering::SeqCst) {
        let window = WINDOW.load(Ordering::SeqCst);
        if window.is_null() {
            break;
        }

        let mut guard = RENDERER.lock().unwrap();
        if let Some(renderer) = guard.as_mut() {
            let w = unsafe { ANativeWindow_getWidth(window) };
            let h = unsafe { ANativeWindow_getHeight(window) };
            if w > 0 && h > 0 {
                let (w, h) = (w as u32, h as u32);
                if w != renderer.width() || h != renderer.height() {
                    renderer.resize(w, h);
                }
                renderer.render();
            }
        }
        drop(guard);

        if !RUNNING.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(16));
    }
}

// ---------------------------------------------------------------------------
// JNI
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeInitSurface(
    env: JNIEnv,
    _class: JClass,
    surface: JObject,
) -> i32 {
    unsafe {
        let window = ANativeWindow_fromSurface(
            env.get_raw() as *mut c_void,
            surface.into_raw(),
        );
        if window.is_null() {
            return 1;
        }
        let window = ANativeWindow_acquire(window);

        let Some(renderer) = Renderer::new(window) else {
            ANativeWindow_release(window);
            return 2;
        };

        WINDOW.store(window, Ordering::SeqCst);
        *RENDERER.lock().unwrap() = Some(renderer);
        RUNNING.store(true, Ordering::SeqCst);
        let handle = thread::spawn(render_loop);
        *THREAD.lock().unwrap() = Some(handle);
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeReleaseSurface(
    _env: JNIEnv,
    _class: JClass,
) {
    RUNNING.store(false, Ordering::SeqCst);
    if let Some(handle) = THREAD.lock().unwrap().take() {
        let _ = handle.join();
    }
    *RENDERER.lock().unwrap() = None;

    let window = WINDOW.swap(ptr::null_mut(), Ordering::SeqCst);
    if !window.is_null() {
        unsafe { ANativeWindow_release(window); }
    }
}

#[no_mangle]
pub extern "system" fn Java_org_wezterm_android_SurfaceHost_nativeResizeSurface(
    _env: JNIEnv,
    _class: JClass,
    _width: i32,
    _height: i32,
) -> i32 {
    // The render loop reads the real ANativeWindow size each frame and
    // recreates the swapchain/EGL surface there. Keeping this hook means the
    // Kotlin lifecycle contract stays stable for the core-rendering phase.
    0
}